//! [`LiveLimits`]: every default and bound of ADR 0008 sections 1 and 4-8, validated once.
//!
//! [`LiveLimitsInput`] is the unvalidated record (the config loader fills it, `Default` is the ADR
//! default); [`LiveLimits::new`] refuses it with a typed [`LimitsError`] naming the key, or returns
//! the validated, immutable value. Checks run in this order and the first failure is returned:
//! ranges (table below), the event bound, per-principal and "of which" values against their
//! totals, the live sub-cap against the media budget, the window coherence rules, and last the
//! cap-sum invariant ([`check_cap_sum`]).
//!
//! | key | default | range |
//! |---|---|---|
//! | `live.tee_bytes`, `live.window_bytes` | 24 MiB | 18-128 MiB |
//! | `live.window_max_entries` | 4096 | 256-65536 |
//! | `live.window_max_age_secs` | 30 | 5-120 |
//! | `live.window_min_ms` | 3000 | 1000-10000 |
//! | `live.source_stall_secs` | 10 | 3-60 |
//! | `live.sub_linger_secs` | 30 | 5-600 |
//! | `live.sub_start_secs` | 8 | 2-30 |
//! | `live.lag_persist_secs` | 3 | 1-10 |
//! | `live.join_burst_secs` | 10 | 2-30 |
//! | `live.write_timeout_secs` | 5 | 1-30 |
//! | `live.idle_media_secs` | 60 | 20-300 |
//! | `api.slot_wait_secs` | 10 | 1-60 |
//! | `live.max_streams` / `_per_principal` | 32 / 16 | 1-64 / 1-32 |
//! | `live.remote_streams` / `_per_principal` | 8 / 4 | 0-32 / 0-16 |
//! | `api.event_ws_max_connections` (ADR 0007) | 16 | 1-64 |
//! | `clip.max_concurrent` / `_per_principal` | 4 / 2 | 1-8 / 1-4 |
//! | `api.max_downloads` / `_per_principal` | 8 / 4 | 1-32 / 1-16 |
//! | `live.max_media_streams_per_connection` | 12 | 3-12 |
//! | `api.max_transfer_secs` | 3600 | 60-3600 |
//! | `live.max_live_streams_per_connection` | `min(10, budget - 2)` | 1-10, at most budget - 2 |
//!
//! Coherence: `window_max_age_secs` must exceed `window_min_ms` + 3.5 s and `source_stall_secs`;
//! a per-principal value must not exceed its total; `remote_streams` must not exceed
//! `max_streams` (it is "of which"); the sum of live streams, event sockets, clips and downloads
//! must not exceed 128.

#[cfg(test)]
mod tests;

/// Largest permitted sum of every WebSocket and live class total (half of ADR 0004's 256 permits).
pub const MAX_CAP_SUM: u32 = 128;

const MIB: u64 = 1024 * 1024;
const MIN_WINDOW_SLACK_MS: u64 = 3500;

/// Why a [`LiveLimitsInput`] was refused. One variant per cause (ERR-6); each names its keys and
/// the observed numbers, never anything else (ERR-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LimitsError {
    /// A value is outside the range of its key.
    #[error("{key} is {value}, outside {min} to {max}")]
    OutOfRange {
        /// The config key.
        key: &'static str,
        /// The refused value.
        value: u64,
        /// Smallest legal value.
        min: u64,
        /// Largest legal value.
        max: u64,
    },
    /// `api.event_ws_max_connections` is outside 1 to 64 (ADR 0007).
    #[error("api.event_ws_max_connections is {value}, outside 1 to 64")]
    EventBound {
        /// The refused value.
        value: u32,
    },
    /// A per-principal (or "of which") value exceeds its total.
    #[error("{key} is {value}, above {total_key} which is {total}")]
    AboveTotal {
        /// The per-principal key.
        key: &'static str,
        /// Its value.
        value: u32,
        /// The total key.
        total_key: &'static str,
        /// The total's value.
        total: u32,
    },
    /// The live sub-cap leaves fewer than 2 slots of the media budget for clips and downloads.
    #[error(
        "live.max_live_streams_per_connection is {sub_cap}, above live.max_media_streams_per_connection ({budget}) minus 2"
    )]
    SubCapAboveBudget {
        /// The sub-cap.
        sub_cap: u32,
        /// The media-stream budget.
        budget: u32,
    },
    /// `live.window_max_age_secs` is not above `live.window_min_ms` plus 3.5 s.
    #[error(
        "live.window_max_age_secs is {age_secs}, not above live.window_min_ms ({min_ms}) plus 3.5 s"
    )]
    WindowAgeNotAboveMin {
        /// The age bound, seconds.
        age_secs: u32,
        /// The time target, milliseconds.
        min_ms: u32,
    },
    /// `live.window_max_age_secs` is not above `live.source_stall_secs`.
    #[error(
        "live.window_max_age_secs is {age_secs}, not above live.source_stall_secs ({stall_secs})"
    )]
    WindowAgeNotAboveStall {
        /// The age bound, seconds.
        age_secs: u32,
        /// The stall bound, seconds.
        stall_secs: u32,
    },
    /// The sum of live streams, event sockets, clips and downloads exceeds 128.
    #[error("live streams, event sockets, clips and downloads sum to {sum}, above {max}")]
    CapSumTooLarge {
        /// The sum (saturating).
        sum: u32,
        /// The limit, [`MAX_CAP_SUM`].
        max: u32,
    },
}

/// The cap-sum invariant of ADR 0008 section 7, the one function every caller uses: the four
/// class totals must sum to at most [`MAX_CAP_SUM`]. Returns the sum.
///
/// # Errors
/// [`LimitsError::CapSumTooLarge`].
pub fn check_cap_sum(
    live_streams: u32,
    event_sockets: u32,
    clips: u32,
    downloads: u32,
) -> Result<u32, LimitsError> {
    let sum = sum_of(live_streams, event_sockets, clips, downloads);
    if sum > MAX_CAP_SUM {
        Err(LimitsError::CapSumTooLarge {
            sum,
            max: MAX_CAP_SUM,
        })
    } else {
        Ok(sum)
    }
}

/// The one sum of the four class totals (saturating, SEC-3).
const fn sum_of(live_streams: u32, event_sockets: u32, clips: u32, downloads: u32) -> u32 {
    live_streams
        .saturating_add(event_sockets)
        .saturating_add(clips)
        .saturating_add(downloads)
}

macro_rules! limits {
    ($($(#[$m:meta])* $name:ident : $ty:ty = $default:expr;)*) => {
        /// The unvalidated record of live limits. Field names are the config keys without their
        /// section prefix; `Default` is ADR 0008's defaults.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct LiveLimitsInput {
            $($(#[$m])* pub $name: $ty,)*
            /// `live.max_live_streams_per_connection`; `None` is the default `min(10, budget - 2)`.
            pub max_live_streams_per_connection: Option<u32>,
        }

        impl Default for LiveLimitsInput {
            fn default() -> Self {
                Self { $($name: $default,)* max_live_streams_per_connection: None }
            }
        }

        impl LiveLimits {
            $($(#[$m])* #[must_use] pub const fn $name(&self) -> $ty { self.$name })*
        }

        /// Validated live limits; see the module documentation.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct LiveLimits {
            $($name: $ty,)*
            max_live_streams_per_connection: u32,
        }

        impl LiveLimits {
            fn from_input(i: LiveLimitsInput, sub_cap: u32) -> Self {
                Self { $($name: i.$name,)* max_live_streams_per_connection: sub_cap }
            }
        }
    };
}

limits! {
    /// `live.tee_bytes`: the byte budget of one hub's tee.
    tee_bytes: u64 = 24 * MIB;
    /// `live.window_bytes`: the hard cap of one hub's retained window.
    window_bytes: u64 = 24 * MIB;
    /// `live.window_max_entries`.
    window_max_entries: u32 = 4096;
    /// `live.window_max_age_secs`: the monotonic age bound.
    window_max_age_secs: u32 = 30;
    /// `live.window_min_ms`: the time target below the cap.
    window_min_ms: u32 = 3000;
    /// `live.source_stall_secs`: a stall longer than this ends the epoch.
    source_stall_secs: u32 = 10;
    /// `live.sub_linger_secs`: how long the sub hub outlives its last subscriber.
    sub_linger_secs: u32 = 30;
    /// `live.sub_start_secs`: the wait for an init segment and first keyframe. The api clamps the
    /// wait it applies to the request timeout (30 s) minus 5 s, so a value above 25 gives 25.
    sub_start_secs: u32 = 8;
    /// `live.lag_persist_secs`.
    lag_persist_secs: u32 = 3;
    /// `live.join_burst_secs`.
    join_burst_secs: u32 = 10;
    /// `live.write_timeout_secs`.
    write_timeout_secs: u32 = 5;
    /// `live.idle_media_secs`.
    idle_media_secs: u32 = 60;
    /// `api.slot_wait_secs`: the wait for a `ConcurrencyLimit` slot before `503`.
    slot_wait_secs: u32 = 10;
    /// `live.max_streams`: live streams, all transports.
    max_streams: u32 = 32;
    /// `live.max_streams_per_principal`.
    max_streams_per_principal: u32 = 16;
    /// `live.remote_streams`: of which `remote` clients.
    remote_streams: u32 = 8;
    /// `live.remote_streams_per_principal`.
    remote_streams_per_principal: u32 = 4;
    /// `api.event_ws_max_connections` (ADR 0007), counted in the cap sum.
    event_ws_max_connections: u32 = 16;
    /// `clip.max_concurrent`.
    clip_max_concurrent: u32 = 4;
    /// `clip.max_concurrent_per_principal`.
    clip_max_concurrent_per_principal: u32 = 2;
    /// `api.max_downloads`.
    max_downloads: u32 = 8;
    /// `api.max_downloads_per_principal`.
    max_downloads_per_principal: u32 = 4;
    /// `live.max_media_streams_per_connection`: live + clip + recap + download on one h2 connection.
    max_media_streams_per_connection: u32 = 12;
    /// `api.max_transfer_secs`: the longest a download, clip or recap may last (owner ruling
    /// 2026-12-05, ADR 0008 section 10). The limit only tightens: its ceiling is the 1 h default.
    max_transfer_secs: u32 = 3600;
}

impl LiveLimits {
    /// `live.max_live_streams_per_connection`, the live sub-cap inside the media budget.
    #[must_use]
    pub const fn max_live_streams_per_connection(&self) -> u32 {
        self.max_live_streams_per_connection
    }

    /// The sum checked by [`check_cap_sum`] for these limits.
    #[must_use]
    pub fn cap_sum(&self) -> u32 {
        sum_of(
            self.max_streams,
            self.event_ws_max_connections,
            self.clip_max_concurrent,
            self.max_downloads,
        )
    }

    /// Validates `input`.
    ///
    /// # Errors
    /// [`LimitsError`] for the first rule that fails, in the order of the module documentation.
    pub fn new(input: LiveLimitsInput) -> Result<Self, LimitsError> {
        let i = input;
        check_ranges(&i)?;
        let budget = i.max_media_streams_per_connection;
        let sub_cap = i
            .max_live_streams_per_connection
            .unwrap_or_else(|| budget.saturating_sub(2).min(10));
        range32("live.max_live_streams_per_connection", sub_cap, 1, 10)?;
        check_relations(&i, sub_cap)?;
        check_window(&i)?;
        check_cap_sum(
            i.max_streams,
            i.event_ws_max_connections,
            i.clip_max_concurrent,
            i.max_downloads,
        )?;
        Ok(Self::from_input(i, sub_cap))
    }
}

fn check_ranges(i: &LiveLimitsInput) -> Result<(), LimitsError> {
    range("live.tee_bytes", i.tee_bytes, 18 * MIB, 128 * MIB)?;
    range("live.window_bytes", i.window_bytes, 18 * MIB, 128 * MIB)?;
    range32("live.window_max_entries", i.window_max_entries, 256, 65536)?;
    range32("live.window_max_age_secs", i.window_max_age_secs, 5, 120)?;
    range32("live.window_min_ms", i.window_min_ms, 1000, 10000)?;
    range32("live.source_stall_secs", i.source_stall_secs, 3, 60)?;
    range32("live.sub_linger_secs", i.sub_linger_secs, 5, 600)?;
    range32("live.sub_start_secs", i.sub_start_secs, 2, 30)?;
    range32("live.lag_persist_secs", i.lag_persist_secs, 1, 10)?;
    range32("live.join_burst_secs", i.join_burst_secs, 2, 30)?;
    range32("live.write_timeout_secs", i.write_timeout_secs, 1, 30)?;
    range32("live.idle_media_secs", i.idle_media_secs, 20, 300)?;
    range32("api.slot_wait_secs", i.slot_wait_secs, 1, 60)?;
    range32("live.max_streams", i.max_streams, 1, 64)?;
    range32(
        "live.max_streams_per_principal",
        i.max_streams_per_principal,
        1,
        32,
    )?;
    range32("live.remote_streams", i.remote_streams, 0, 32)?;
    range32(
        "live.remote_streams_per_principal",
        i.remote_streams_per_principal,
        0,
        16,
    )?;
    if !(1..=64).contains(&i.event_ws_max_connections) {
        return Err(LimitsError::EventBound {
            value: i.event_ws_max_connections,
        });
    }
    range32("clip.max_concurrent", i.clip_max_concurrent, 1, 8)?;
    range32(
        "clip.max_concurrent_per_principal",
        i.clip_max_concurrent_per_principal,
        1,
        4,
    )?;
    range32("api.max_downloads", i.max_downloads, 1, 32)?;
    range32(
        "api.max_downloads_per_principal",
        i.max_downloads_per_principal,
        1,
        16,
    )?;
    range32(
        "live.max_media_streams_per_connection",
        i.max_media_streams_per_connection,
        3,
        12,
    )?;
    range32("api.max_transfer_secs", i.max_transfer_secs, 60, 3600)
}

fn check_relations(i: &LiveLimitsInput, sub_cap: u32) -> Result<(), LimitsError> {
    above_total(
        "live.max_streams_per_principal",
        i.max_streams_per_principal,
        "live.max_streams",
        i.max_streams,
    )?;
    above_total(
        "live.remote_streams",
        i.remote_streams,
        "live.max_streams",
        i.max_streams,
    )?;
    above_total(
        "live.remote_streams_per_principal",
        i.remote_streams_per_principal,
        "live.remote_streams",
        i.remote_streams,
    )?;
    above_total(
        "clip.max_concurrent_per_principal",
        i.clip_max_concurrent_per_principal,
        "clip.max_concurrent",
        i.clip_max_concurrent,
    )?;
    above_total(
        "api.max_downloads_per_principal",
        i.max_downloads_per_principal,
        "api.max_downloads",
        i.max_downloads,
    )?;
    let budget = i.max_media_streams_per_connection;
    if sub_cap > budget.saturating_sub(2) {
        return Err(LimitsError::SubCapAboveBudget { sub_cap, budget });
    }
    Ok(())
}

fn check_window(i: &LiveLimitsInput) -> Result<(), LimitsError> {
    // 64-bit arithmetic: the age in ms cannot overflow, and 3.5 s is not a whole second.
    if u64::from(i.window_max_age_secs).saturating_mul(1000)
        <= u64::from(i.window_min_ms).saturating_add(MIN_WINDOW_SLACK_MS)
    {
        return Err(LimitsError::WindowAgeNotAboveMin {
            age_secs: i.window_max_age_secs,
            min_ms: i.window_min_ms,
        });
    }
    if i.window_max_age_secs <= i.source_stall_secs {
        return Err(LimitsError::WindowAgeNotAboveStall {
            age_secs: i.window_max_age_secs,
            stall_secs: i.source_stall_secs,
        });
    }
    Ok(())
}

fn range(key: &'static str, value: u64, min: u64, max: u64) -> Result<(), LimitsError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(LimitsError::OutOfRange {
            key,
            value,
            min,
            max,
        })
    }
}

fn range32(key: &'static str, value: u32, min: u32, max: u32) -> Result<(), LimitsError> {
    range(key, u64::from(value), u64::from(min), u64::from(max))
}

fn above_total(
    key: &'static str,
    value: u32,
    total_key: &'static str,
    total: u32,
) -> Result<(), LimitsError> {
    if value > total {
        Err(LimitsError::AboveTotal {
            key,
            value,
            total_key,
            total,
        })
    } else {
        Ok(())
    }
}
