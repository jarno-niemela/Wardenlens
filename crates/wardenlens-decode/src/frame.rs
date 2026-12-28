//! What comes out of a decoder.

use std::fmt;
use std::time::Duration;

use wardenlens_core::time::MonoMs;

use crate::end::Ended;

/// Width of every frame.
pub const FRAME_WIDTH: usize = 320;
/// Height of every frame.
pub const FRAME_HEIGHT: usize = 240;
/// The grey plane of a frame.
pub const LUMA_BYTES: usize = 76_800;
/// A whole frame, yuv420p: the grey plane, then the two colour planes of a quarter each.
pub const FRAME_BYTES: usize = 115_200;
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
    /// The pictures up to this one do not follow each other in time: media or arrival time made a step of over 1 s or ran backwards, or frames
    /// came out for over 1 s of media time while the arrival time stood still. The decoder repeats pictures across a gap, so such a frame must
    /// not count as "nothing moved": the caller starts a new warm-up at **every** frame that says so.
    pub after_gap: bool,
}

impl Frame {
    pub(crate) fn new(picture: Vec<u8>, stamp: crate::timeline::Stamp) -> Self {
        Self {
            picture,
            media: stamp.media,
            arrival: stamp.arrival,
            after_gap: stamp.after_gap,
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
