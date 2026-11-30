//! Pure recording logic: segment cutting, monotonic media time and segment paths.
//!
//! Rules come from ADR 0005 section 2 (segment rule, timestamp policy) and
//! section 3 (on-disk layout). Nothing here performs I/O or reads a clock; the
//! recorder supplies arrival times and RTP timestamps.

mod clock;
mod path;
mod segmenter;

pub use crate::camera::CameraId;
pub use clock::{MAX_STEP_TICKS, MediaClock};
pub(crate) use path::civil_from_days;
pub use path::{RecordingError, RelPath};
pub use segmenter::{
    Decision, FrameMeta, MAX_FRAGMENT_BYTES, MAX_FRAME_BYTES, PushError, Pushed, SegmentConfig,
    SegmentRecord, Segmenter,
};
