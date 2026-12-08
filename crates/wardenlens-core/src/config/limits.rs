//! The transfer, clip and recap limits (ADR 0008 sections 7 and 10, #598): `api.max_downloads`,
//! `api.max_downloads_per_principal`, `api.max_transfer_secs`, `clip.*`, `recap.*` and
//! `live.max_media_streams_per_connection`. Each value is range-checked here (so the error names
//! the key) and then validated once more, together, through the core [`LiveLimits`] and
//! [`ClipLimits`] types, which own the relations (a per-principal cap above its total, the cap
//! sum of 128). The service reads these two values and nothing else, so live, downloads, clips and
//! recaps share one per-connection media budget.

use toml::Table;

use super::error::ConfigError;
use super::{ranged, section};
use crate::live::{ClipLimits, LimitsError, LiveLimits, LiveLimitsInput, MAX_CAP_SUM};

const MIB: i64 = 1024 * 1024;

/// The validated limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Limits {
    pub(super) live: LiveLimits,
    pub(super) clip: ClipLimits,
}

/// Parses and validates the keys. `event_ws_max_connections` is the already validated
/// `api.event_ws_max_connections`, which counts in the cap sum.
pub(super) fn parse(root: &Table, event_ws_max_connections: u32) -> Result<Limits, ConfigError> {
    let live = live_limits(root, event_ws_max_connections)?;
    let clip = clip_limits(root)?;
    Ok(Limits { live, clip })
}

fn live_limits(root: &Table, event_ws_max_connections: u32) -> Result<LiveLimits, ConfigError> {
    let (api, clip, live) = (
        section(root, "api")?,
        section(root, "clip")?,
        section(root, "live")?,
    );
    let d = LiveLimitsInput::default();
    let max_downloads = ranged(
        api,
        "max_downloads",
        "api.max_downloads",
        1,
        32,
        i64::from(d.max_downloads),
    )?;
    let max_downloads_per_principal = ranged(
        api,
        "max_downloads_per_principal",
        "api.max_downloads_per_principal",
        1,
        16,
        i64::from(d.max_downloads_per_principal.min(max_downloads)),
    )?;
    let max_transfer_secs = ranged(
        api,
        "max_transfer_secs",
        "api.max_transfer_secs",
        60,
        3600,
        i64::from(d.max_transfer_secs),
    )?;
    let clip_max_concurrent = ranged(
        clip,
        "max_concurrent",
        "clip.max_concurrent",
        1,
        8,
        i64::from(d.clip_max_concurrent),
    )?;
    let clip_max_concurrent_per_principal = ranged(
        clip,
        "max_concurrent_per_principal",
        "clip.max_concurrent_per_principal",
        1,
        4,
        i64::from(d.clip_max_concurrent_per_principal.min(clip_max_concurrent)),
    )?;
    let max_media_streams_per_connection = ranged(
        live,
        "max_media_streams_per_connection",
        "live.max_media_streams_per_connection",
        3,
        12,
        i64::from(d.max_media_streams_per_connection),
    )?;
    LiveLimits::new(LiveLimitsInput {
        event_ws_max_connections,
        clip_max_concurrent,
        clip_max_concurrent_per_principal,
        max_downloads,
        max_downloads_per_principal,
        max_media_streams_per_connection,
        max_transfer_secs,
        ..d
    })
    .map_err(limits_error)
}

fn clip_limits(root: &Table) -> Result<ClipLimits, ConfigError> {
    let (clip, recap) = (section(root, "clip")?, section(root, "recap")?);
    let c = ClipLimits::default();
    let span = ranged(
        clip,
        "max_span_secs",
        "clip.max_span_secs",
        10,
        900,
        i64::from(c.max_span_secs()),
    )?;
    let bytes = ranged(
        clip,
        "max_bytes",
        "clip.max_bytes",
        16 * MIB,
        2048 * MIB,
        i64::try_from(c.max_bytes()).unwrap_or(i64::MAX),
    )?;
    let fragments = ranged(
        clip,
        "max_fragments",
        "clip.max_fragments",
        1000,
        100_000,
        i64::from(c.max_fragments()),
    )?;
    let recap_max = ranged(
        recap,
        "max_secs",
        "recap.max_secs",
        5,
        120,
        i64::from(c.recap_max_secs()),
    )?;
    let recap_window = ranged(
        recap,
        "window_secs",
        "recap.window_secs",
        60,
        3600,
        i64::from(c.recap_window_secs()),
    )?;
    ClipLimits::new(span, u64::from(bytes), fragments)
        .and_then(|l| l.with_recap(recap_max, recap_window))
        .map_err(limits_error)
}

/// A core refusal as a config error. The message never carries the value (SEC-6): a relation
/// names its two keys, a range its bounds.
fn limits_error(e: LimitsError) -> ConfigError {
    match e {
        LimitsError::OutOfRange { key, min, max, .. } => ConfigError::OutOfRange {
            key,
            min: i64::try_from(min).unwrap_or(i64::MAX),
            max: i64::try_from(max).unwrap_or(i64::MAX),
        },
        LimitsError::AboveTotal { key, total_key, .. } => {
            ConfigError::AboveTotal { key, total_key }
        }
        LimitsError::CapSumTooLarge { .. } => ConfigError::CapSumTooLarge { max: MAX_CAP_SUM },
        // `LimitsError` is non-exhaustive and the other causes need keys this loader does not
        // read: refuse, naming no key rather than guessing one.
        _ => ConfigError::LimitsRefused,
    }
}
