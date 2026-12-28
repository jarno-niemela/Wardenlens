//! A decoded picture and its time.

use core::fmt;

use thiserror::Error;

use super::constants::{FRAME_BYTES, LONGEST_STEP_MS, PIXELS};
use crate::time::{DurationMs, MonoMs};

/// One decoded picture: yuv420p, 320x240, exactly [`FRAME_BYTES`] bytes.
///
/// It borrows the buffer of the decoder. Holding one proves the size.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Frame<'a> {
    luma: &'a [u8],
    chroma: &'a [u8],
}

impl<'a> Frame<'a> {
    /// The brightness of each pixel, row by row.
    pub(super) const fn luma(self) -> &'a [u8] {
        self.luma
    }

    /// The U plane, then the V plane.
    pub(super) const fn chroma(self) -> &'a [u8] {
        self.chroma
    }
}

impl<'a> TryFrom<&'a [u8]> for Frame<'a> {
    type Error = FrameSizeError;

    fn try_from(bytes: &'a [u8]) -> Result<Self, Self::Error> {
        match bytes.split_at_checked(PIXELS) {
            Some((luma, chroma)) if bytes.len() == FRAME_BYTES => Ok(Self { luma, chroma }),
            _ => Err(FrameSizeError {
                actual: bytes.len(),
            }),
        }
    }
}

/// Shows no pixels: they are pictures of somebody's home, and 115,200 numbers.
impl fmt::Debug for Frame<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame").finish_non_exhaustive()
    }
}

/// The bytes are not one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("a frame has {FRAME_BYTES} bytes, got {actual}")]
pub struct FrameSizeError {
    actual: usize,
}

/// When a frame was filmed and when it reached us (ADR 0017 section 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameTime {
    /// Position in the stream.
    pub media: DurationMs,
    /// Arrival of the newest fragment that belongs to the frame.
    pub arrival: MonoMs,
}

impl FrameTime {
    /// Whether a frame at this time continues the pictures of the one at
    /// `earlier`: neither time went back or on by more than 1 s.
    pub(super) fn continues(self, earlier: Self) -> bool {
        let near = |now: u64, then: u64| {
            now.checked_sub(then)
                .is_some_and(|step| step <= LONGEST_STEP_MS)
        };
        near(self.media.as_millis(), earlier.media.as_millis())
            && near(self.arrival.as_millis(), earlier.arrival.as_millis())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn accepts_only_the_exact_size() {
        for (len, ok) in [
            (0, false),
            (1, false),
            (PIXELS - 1, false),
            (PIXELS, false),
            (FRAME_BYTES - 1, false),
            (115_200, true),
            (FRAME_BYTES + 1, false),
            (2 * FRAME_BYTES, false),
        ] {
            let bytes = vec![0; len];
            let frame = Frame::try_from(bytes.as_slice());
            assert_eq!(frame.is_ok(), ok, "{len} bytes");
            if let Err(error) = frame {
                assert_eq!(
                    error.to_string(),
                    format!("a frame has 115200 bytes, got {len}")
                );
            }
        }
    }

    proptest! {
        #[test]
        fn any_other_size_is_an_error(len in 0_usize..300_000, value: u8) {
            let bytes = vec![value; len];
            prop_assert_eq!(Frame::try_from(bytes.as_slice()).is_ok(), len == 115_200);
        }
    }

    #[test]
    fn splits_luma_from_chroma() {
        let mut bytes = vec![7; 76_800];
        bytes.resize(115_200, 9);
        let frame = Frame::try_from(bytes.as_slice()).unwrap();
        assert!(frame.luma().len() == 76_800 && frame.luma().iter().all(|&v| v == 7));
        assert!(frame.chroma().len() == 38_400 && frame.chroma().iter().all(|&v| v == 9));
    }

    #[test]
    fn debug_shows_no_pixels() {
        let bytes = vec![77; FRAME_BYTES];
        let shown = format!("{:?}", Frame::try_from(bytes.as_slice()).unwrap());
        assert_eq!(shown, "Frame { .. }");
    }

    #[test]
    fn a_step_of_more_than_a_second_or_backwards_does_not_continue() {
        let at = |media, arrival| FrameTime {
            media: DurationMs::from_millis(media),
            arrival: MonoMs::from_millis(arrival),
        };
        let before = at(5000, 9000);
        for (media, arrival, continues) in [
            (5200, 9200, true),
            (5000, 9000, true),
            (6000, 10_000, true),
            (6001, 9200, false),
            (5200, 10_001, false),
            (4999, 9200, false),
            (5200, 8999, false),
            (u64::MAX, u64::MAX, false),
        ] {
            assert_eq!(
                at(media, arrival).continues(before),
                continues,
                "{media} {arrival}"
            );
        }
    }
}
