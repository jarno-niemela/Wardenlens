//! `[mode] max` and the mode gating of config keys (ADR 0014 sections 5 and 6). Pure.
//!
//! Every key the walker accepts is in exactly one of [`MODE_GATED_KEYS`] and [`NO_EGRESS_KEYS`]
//! (the `gate_tests` completeness test enumerates [`super::keys`]), so a new key cannot skip the
//! decision (SEC-10). A gated key at its off value is accepted in every mode; at any other value
//! it is refused below its mode, never ignored. The error never carries the value.

use std::str::FromStr;

use toml::{Table, Value};

use super::keys;
use super::{ConfigError, reject_unknown};
use crate::mode::Mode;

/// Keys that can make a connection or widen who may connect, with the lowest mode that allows a
/// non-off value. These are the rows of ADR 0014 section 6 (as amended by ADR 0015, section 6)
/// that name one concrete key. The rows for `backup.*`, `notify.*`, `ai.<feature>.cloud`,
/// `webrtc.ice_servers` and the vendor routes name a family or a route, not a key; the ticket
/// that builds the feature adds its concrete rows here, with the code that reads the key (the
/// tripwire test below fails when the parser starts accepting a gated key without that code).
///
/// The `restream.upstream` and `restream.direct` rows (ADR 0014 section 6, `privacy`) never refuse
/// in `check_mode`: no mode is below `privacy`, and their class check at load enforces them in
/// every mode. They are listed so the keys can never be classed as no-egress: they make
/// connections (egress row E5).
pub const MODE_GATED_KEYS: &[(&str, Mode)] = &[
    // ADR 0015 amendment: a public bind; any value other than `false`.
    ("api.allow_public_bind", Mode::Full),
    // ADR 0014 section 6: `notify.*`, `update.check`; any non-off value.
    ("update.check", Mode::Full),
    // ADR 0014 section 6 / egress row E5: connections, enforced by the class check at load.
    ("restream.upstream", Mode::Privacy),
    ("restream.direct", Mode::Privacy),
];

/// Keys that cannot make a connection or widen who may connect (ADR 0014 section 6): the keys
/// the parser accepts today, `mode.max` (the ceiling itself), the four `remote.*` keys and
/// `live.tailnet_networks` of ADR 0015 section 6 (`tailscaled` is a separate process, the socket
/// is local IPC). Rows are the contract (ADR 0014 section 6), so the not-yet-parsed ADR 0015 keys
/// are listed now.
pub const NO_EGRESS_KEYS: &[&str] = &[
    "mode.max",
    "api.listen",
    "api.allow_unspecified_bind",
    "api.allow_cgnat_bind",
    "api.tls_cert_file",
    "api.tls_key_file",
    "api.allowed_origins",
    "api.hsts_max_age_secs",
    "api.trusted_proxies",
    "api.event_ws_max_connections",
    "api.event_ws_per_principal",
    "api.max_downloads",
    "api.max_downloads_per_principal",
    "api.max_transfer_secs",
    "auth.session_idle_secs",
    "auth.session_absolute_secs",
    "ui.assets_dir",
    "service.environment",
    "live.local_networks",
    "live.tailnet_networks",
    "live.max_media_streams_per_connection",
    "clip.max_concurrent",
    "clip.max_concurrent_per_principal",
    "clip.max_span_secs",
    "clip.max_bytes",
    "clip.max_fragments",
    "recap.max_secs",
    "recap.window_secs",
    // A second stream of a camera that is recorded anyway: no host that is not contacted without it.
    "analysis.enabled",
    "storage.hot_root",
    "storage.archive_root",
    "storage.hot_min_free_percent",
    "storage.archive_min_free_percent",
    "storage.hot_max_age",
    "storage.max_actions_per_tick",
    "recording.segment_target_secs",
    "database.path",
    "secrets.key_file",
    "remote.access",
    "remote.proxy_listen",
    "remote.allow_unprivileged_proxy_port",
    "remote.tailscaled_socket",
];

/// `[mode] max`; `privacy` when the section or the key is absent.
pub(super) fn parse_ceiling(root: &Table) -> Result<Mode, ConfigError> {
    let section = super::section(root, "mode")?;
    reject_unknown(section, &keys::MODE)?;
    match section.get("max") {
        None => Ok(Mode::Privacy),
        Some(Value::String(s)) => {
            Mode::from_str(s).map_err(|_| ConfigError::UnknownMode { key: "mode.max" })
        }
        Some(_) => Err(ConfigError::WrongType { key: "mode.max" }),
    }
}

/// The first row of `rows` whose key `is_set` and whose mode is above `effective`, as an error.
pub(super) fn first_refusal(
    rows: &[(&'static str, Mode)],
    is_set: impl Fn(&str) -> bool,
    effective: Mode,
) -> Result<(), ConfigError> {
    for &(key, needed) in rows {
        if effective < needed && is_set(key) {
            return Err(ConfigError::NeedsMode {
                key,
                needed,
                current: effective,
            });
        }
    }
    Ok(())
}
