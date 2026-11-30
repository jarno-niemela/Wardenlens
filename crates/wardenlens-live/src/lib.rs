//! The live frame fan-out hub (ADR 0008 section 1, tickets #299 and #403).
//!
//! One hub per camera and stream role: **one producer** ([`LiveHub`]) offers timestamped frames with
//! [`LiveHub::publish`] (synchronous, never waits, never fails) and **many subscribers** read them through
//! cursors with [`Subscription::next`].
//!
//! # The shared window
//! The retained window is **the only store**: one deque of frames under one mutex, hard-capped by
//! `live.window_bytes` (`W`), `live.window_max_entries` and a monotonic age `live.window_max_age_secs`. A
//! subscriber is a cursor (a few integers); no channel or per-subscriber queue holds frames, so memory is
//! bounded by `W` (the parameter sets are charged inside it) whatever the subscriber count, plus the frames
//! readers currently hold: a reader keeps at most the one `Arc<LiveFrame>` it was last handed alive after the
//! window evicted it. Eviction is in whole GOPs, before
//! every push, on bytes whatever the media clock says. After each keyframe GOPs older than the time target
//! `live.window_min_ms` are dropped (a target below the cap, never a floor).
//!
//! # Lag
//! A subscriber ends `Lagged` when (a) its cursor falls off the window, or (b) after its join burst, the
//! media time still to deliver exceeds `max(3 s, current GOP)` continuously for `live.lag_persist_secs`
//! (the ADR's "persistence" rule: a clock step that the cursor catches up with before the interval elapses
//! lags nobody), or it does not drain its join burst within `live.join_burst_secs`. Boundaries: the burst
//! bound is exceeded strictly after `join_burst_secs`; the persistence bound is met at `lag_persist_secs`.
//! The timer rules run on every publish (dropped frames included), on every join and in [`HubHandle::tick`], not on reads.
//!
//! # Epochs and loss
//! A parameter change, a source stall longer than `live.source_stall_secs` (`SourceLost`) and a rejected
//! (oversize, or charged above `W`) parameter set end the **epoch**: every subscriber ends, the window is cleared, the next epoch
//! starts at the next keyframe. The parameter sets are kept across every epoch end except a parameter
//! change. A **loss** (a discontinuity on a delta frame, an oversize frame) drops frames until the next
//! keyframe and keeps the epoch; subscribers see the hole as [`HubItem::Skipped`]. A **GOP overrun** (the
//! current GOP alone breaks a bound) ends every subscriber `Restarted` and clears the window but keeps the
//! epoch and its clock.
//!
//! # Handles
//! [`LiveHub`] is the producer: dropping the last clone closes the hub (`SourceLost`). [`HubHandle`] only
//! subscribes and does not keep it open. No lock is held across an `.await` (SEC-9).
//!
//! # Not here yet
//! Muxing to fMP4 (the #298 writer, two per stream), the `LiveSource` implementation and the #407 items are
//! ticket #411; the byte-budgeted tee and the recorder path are #412; the on-demand sub-stream hub is #413;
//! the HTTP and WebSocket adapters are #301. The window currently holds frames, not fragments. Nothing in
//! this crate calls [`HubHandle::tick`]: a periodic caller (#411) must, or a source that goes quiet is only
//! noticed at the next publish or join.
//!
//! An ended subscription keeps its `live.max_streams` slot until it is dropped: a server must drop it at the
//! first [`HubItem::End`].

mod hub;
mod limits;
mod window;

pub use hub::{HubError, HubHandle, HubItem, LiveFrame, LiveHub, Subscription};
pub use limits::{FRAME_OVERHEAD_BYTES, MAX_PARAM_SET_BYTES};
pub use wardenlens_core::live::{LimitsError, LiveEndReason, LiveLimits, LiveLimitsInput};

#[cfg(test)]
mod tests;
