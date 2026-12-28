//! What comes out of a decoder.

use std::fmt;
use std::time::Duration;

use wardenlens_core::time::MonoMs;

use crate::end::Ended;

pub use wardenlens_core::motion::{FRAME_BYTES, FRAME_HEIGHT, FRAME_WIDTH};

/// The grey plane of a frame.
pub const LUMA_BYTES: usize = FRAME_WIDTH * FRAME_HEIGHT;
/// Frames per second of media time.
pub(crate) const FRAMES_PER_SECOND: u64 = 5;

/// One small picture.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Frame {
    /// Exactly [`FRAME_BYTES`] bytes.
    picture: Vec<u8>,
    /// The media time it shows, from the first fragment of the session.
    pub media: Duration,
    /// When the newest fragment at or before that media time was taken from the subscription.
    pub arrival: MonoMs,
    /// This picture may be a repeat, or older than its arrival time says, so it must not count as "nothing moved": the caller starts a new
    /// warm-up at **every** frame that says so. True for
    ///
    /// * the frames up to and including the first one after a step of over 1 s, or a step backwards, of media or arrival time;
    /// * video that came in faster than it was filmed, once it gained over 1 s (a join burst, the backlog after a stall), until it is live again
    ///   for a second;
    /// * a frame that comes out over 1 s later than those before it did, and the following ones until the delay is nearly back. The decoder says
    ///   nothing while it cannot decode the video, and then repeats a picture over the whole stretch. A host or a consumer that becomes slower looks
    ///   the same, but its new delay is normal after 25 frames;
    /// * every frame with a delay of over 3 s. With that no warm-up ends. ffmpeg's own delay is up to 1.0 s, at one picture per second 1.8 s.
    ///
    /// * every frame that is [`damaged`](Self::damaged).
    ///
    /// Of video that is lost without a word of the decoder, up to about a second stays unmarked, and up to 7 repeats (1.4 s) at the end of a longer
    /// stretch.
    pub after_gap: bool,
    /// The decoder wrote an error since the frame before, or did so less than about a second of video ago. It conceals what it cannot decode with parts
    /// of the last picture, on time, so nothing else shows it. A camera whose video always makes the decoder complain has only such frames: this tells
    /// it from the other reasons.
    pub damaged: bool,
}

impl Frame {
    pub(crate) fn new(picture: Vec<u8>, stamp: crate::timeline::Stamp) -> Self {
        Self {
            picture,
            media: stamp.media,
            arrival: stamp.arrival,
            after_gap: stamp.after_gap,
            damaged: stamp.damaged,
        }
    }

    /// The whole picture, yuv420p, [`FRAME_BYTES`] bytes.
    #[must_use]
    pub fn yuv420p(&self) -> &[u8] {
        &self.picture
    }

    /// The grey plane, row by row, [`LUMA_BYTES`] bytes.
    #[must_use]
    pub fn luma(&self) -> &[u8] {
        self.picture.get(..LUMA_BYTES).unwrap_or_default()
    }
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("media", &self.media)
            .field("arrival", &self.arrival)
            .field("after_gap", &self.after_gap)
            .field("damaged", &self.damaged)
            .finish_non_exhaustive()
    }
}

/// What [`crate::Decoder::next`] yields, in order.
#[derive(Debug)]
#[non_exhaustive]
pub enum DecoderEvent {
    /// A picture.
    Frame(Frame),
    /// The session ended; its child is dead and reaped. The next one starts after the restart delay, from media time zero.
    Ended(Ended),
}
