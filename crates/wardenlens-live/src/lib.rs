//! The live frame fan-out hub (ADR 0008 section 1, ticket #299).
//!
//! One [`LiveHub`] per camera and stream role: **one producer** offers timestamped frames with
//! [`LiveHub::publish`] (synchronous, never waits, never fails) and **many bounded subscribers** read them
//! with [`Subscription::next`].
//!
//! * A subscriber that cannot keep up is **moved to the next keyframe**: its queue is dropped, the frames
//!   it missed are counted ([`LiveItem::Skipped`], [`Subscription::skipped_total`]) and it resumes at the next
//!   keyframe. It never delays the producer or another subscriber.
//! * The latest SPS/PPS and the current GOP (keyframe plus the frames after it) are kept, so a new
//!   subscriber receives [`LiveItem::Params`] and then a keyframe first and can decode at once.
//! * Subscriber counts, queue lengths and queue bytes are capped by [`LiveLimits`] (SEC-2); frame data is an
//!   `Arc`, shared between subscribers and never copied per subscriber.
//! * No lock is held across an `.await` (SEC-9): the state is a `std::sync::Mutex` taken only in
//!   synchronous sections, and a `tokio::sync::Notify` per subscriber wakes the reader.
//!
//! **Interim structure.** Each subscriber owns a bounded queue of `Arc<Frame>`. ADR 0008 section 1 specifies
//! instead one shared retained window `W` with per-subscriber cursors, epochs, a `lagged` end and a keyframe
//! view. That is ticket #403 (with the core live ports in #402) and replaces this queue; the public surface
//! here (`publish`, `subscribe`, `next`, the caps) is what #403 keeps. Items are [`HubItem`]s: `Params`
//! always precedes the first frame that uses them, for a joiner, a resumed reader and a reader that is keeping
//! up. Dropping the last [`LiveHub`] handle closes the hub.
//!
//! Muxing to fMP4 (#298) and the HTTP and WebSocket adapters (#301) are not here.

mod hub;
mod limits;

pub use hub::{HubError, HubItem, LiveFrame, LiveHub, Subscription};
pub use limits::{FRAME_OVERHEAD_BYTES, LimitsError, LiveLimits, MAX_PARAM_SET_BYTES};

#[cfg(test)]
mod tests;
