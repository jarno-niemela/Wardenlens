//! The live fan-out hub (ADR 0008 section 1, tickets #299, #403 and #411).
//!
//! One hub per camera and stream role: **one producer** ([`LiveHub`]) offers timestamped frames with
//! [`LiveHub::publish`] (synchronous, never waits, never fails) and **many subscribers** read them through
//! cursors with [`Subscription::next`].
//!
//! # The shared window
//! The retained window is **the only store**: two deques of fragments under one mutex, hard-capped by
//! `live.window_bytes` (`W`), `live.window_max_entries` and a monotonic age `live.window_max_age_secs`. A
//! subscriber is a cursor (a few integers); no channel or per-subscriber queue holds frames, so memory is
//! bounded by `W` (the parameter sets are charged inside it) whatever the subscriber count, plus the frames
//! readers currently hold: a reader keeps at most the one `Arc<HubFragment>` it was last handed alive after the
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
//! keyframe and keeps the epoch; subscribers see no hole (the fragment before it spans the gap). A **GOP
//! overrun** (the current GOP alone breaks a bound) ends every all-frames subscriber `Restarted` and clears
//! that window but keeps the epoch, its clock and the key view. The current GOP takes precedence over the key
//! views: the oldest views make room for it before it is declared an overrun.
//!
//! # Handles
//! [`LiveHub`] is the producer: dropping the last clone closes the hub (`SourceLost`). [`HubHandle`] only
//! subscribes and does not keep it open. No lock is held across an `.await` (SEC-9).
//!
//! # Fragments, writers and the ports (ticket #411)
//! The hub fragments what it is offered: two [`wardenlens_mp4::LiveWriter`]s per stream (every access unit,
//! and keyframes only) run behind the window rules, and the window holds **fragments** (a complete `moof` +
//! `mdat`, `Bytes` shared by every subscriber) in two deques: the all-frames one and the **key view**, with
//! its own sequence space, built only while a keyframes subscriber exists. The all-frames writer holds each
//! frame back by one frame to learn its duration, so a fragment appears when the next frame arrives; the held
//! buffer is the frame's own buffer, charged once against `W`. A loss therefore leaves no hole: the held
//! fragment before it spans the gap, and no `tfdt` jumps.
//!
//! Each epoch starts with the init segment the writers announce; a subscription carries it
//! ([`Subscription::init`]). Without parameter sets there is no init segment and no epoch: a frame without
//! them before the first init is refused, and [`HubError::NotStarted`] answers a join. The parameter sets
//! travel with every frame the hub feeds the writers, so a frame a writer rejects does not consume them. A
//! B slice is sticky ([`HubError::BFrames`]). A frame a writer refuses is a loss, any other refusal ends the
//! epoch.
//!
//! [`HubHandle`] implements the core [`LiveSource`](wardenlens_core::live::LiveSource) port and
//! [`Subscription`] its `LiveSubscription`. The timer rules (source stall, join burst, lag persistence) also
//! run on every publish; for a source that went quiet spawn [`run_ticks`] next to the producer, which calls
//! [`HubHandle::tick`] every [`TICK_INTERVAL`] until the hub closes. The byte-budgeted tee and the recorder
//! path are #412 (see [`tee()`], [`forward`], [`spawn_producer`]); the on-demand sub-stream hub is #413; the HTTP and WebSocket adapters are #301. The memory
//! of the writers' init segments and parameter copies (a few KiB per stream) is not charged against `W`.
//!
//! An ended subscription keeps its `live.max_streams` slot until it is dropped: a server must drop it at the
//! first [`HubItem::End`].

mod hub;
mod limits;
mod tee;
mod window;

pub use hub::{
    HubError, HubFragment, HubHandle, HubItem, LiveHub, Subscription, TICK_INTERVAL, run_ticks,
};
pub use limits::{FRAME_OVERHEAD_BYTES, MAX_PARAM_SET_BYTES};
pub use tee::{
    LiveTee, ProducerTasks, Staged, TeeReceiver, forward, run_pump, spawn_producer, tee,
};
pub use wardenlens_core::live::{LimitsError, LiveEndReason, LiveLimits, LiveLimitsInput};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_fragments;
#[cfg(test)]
mod tests_tee;
