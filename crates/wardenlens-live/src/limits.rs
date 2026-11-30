//! Constants of the hub's accounting (SEC-2) and the derived caps of one hub. The configurable values live
//! in core's [`LiveLimits`](wardenlens_core::live::LiveLimits), validated once (ADR 0008 sections 1, 7, 10).

use wardenlens_core::live::LiveLimits;

/// Bytes charged per retained frame on top of its buffer: the window slot, the `Frame` struct and the `Arc`
/// header (ADR 0008 section 1 uses the same conservative 256).
pub const FRAME_OVERHEAD_BYTES: usize = 256;

/// Longest SPS or PPS the hub will accept, the same bound the ingest crate enforces. A frame whose parameter
/// set is longer is **rejected** (not forwarded): it is dropped as a loss, the parameters it replaces are
/// forgotten (they no longer describe the stream) and every subscriber's epoch ends.
pub const MAX_PARAM_SET_BYTES: usize = 4096;

/// A hub's caps in the units the window works in, derived once from [`LiveLimits`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Caps {
    /// `live.window_bytes`: the hard cap on retained bytes (frames and the parameter charge).
    pub(crate) window_bytes: usize,
    /// `live.window_max_entries`.
    pub(crate) max_entries: usize,
    /// `live.window_max_age_secs`, ms.
    pub(crate) max_age_ms: u64,
    /// `live.window_min_ms`, 90 kHz ticks.
    pub(crate) min_ticks: u64,
    /// `live.source_stall_secs`, ms.
    pub(crate) stall_ms: u64,
    /// `live.lag_persist_secs`, ms.
    pub(crate) persist_ms: u64,
    /// `live.join_burst_secs`, ms.
    pub(crate) burst_ms: u64,
    /// `live.max_streams`: subscribers one hub accepts.
    pub(crate) max_subscribers: usize,
}

/// The media-time floor of the lag threshold (ADR 0008 section 1: `max(3 s, current GOP)`), in ticks.
pub(crate) const LAG_FLOOR_TICKS: u64 = 3 * TICKS_PER_SEC;
pub(crate) const TICKS_PER_SEC: u64 = 90_000;

impl Caps {
    pub(crate) fn new(l: &LiveLimits) -> Self {
        let secs_ms = |s: u32| u64::from(s).saturating_mul(1000);
        Self {
            window_bytes: usize::try_from(l.window_bytes()).unwrap_or(usize::MAX),
            max_entries: usize::try_from(l.window_max_entries()).unwrap_or(usize::MAX),
            max_age_ms: secs_ms(l.window_max_age_secs()),
            min_ticks: u64::from(l.window_min_ms()).saturating_mul(TICKS_PER_SEC / 1000),
            stall_ms: secs_ms(l.source_stall_secs()),
            persist_ms: secs_ms(l.lag_persist_secs()),
            burst_ms: secs_ms(l.join_burst_secs()),
            max_subscribers: usize::try_from(l.max_streams()).unwrap_or(usize::MAX),
        }
    }
}
