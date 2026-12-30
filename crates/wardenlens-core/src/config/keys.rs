//! The one place that says which keys the walker accepts (ADR 0014 section 6).
//!
//! [`reject_unknown`](super::reject_unknown) takes a [`SectionKeys`], never a literal list, so the
//! walker cannot accept a key that [`SECTIONS`] does not list. The completeness test in
//! `gate_tests` enumerates [`SECTIONS`] and checks each key against the two gating lists.

/// A table of the config and the keys it accepts.
#[derive(Debug)]
pub(super) struct SectionKeys {
    /// The section name, `<root>` for the top level.
    pub(super) name: &'static str,
    /// The keys it accepts; for `<root>` these are the section names.
    pub(super) keys: &'static [&'static str],
}

pub(super) const ROOT: SectionKeys = SectionKeys {
    name: "<root>",
    keys: &[
        "api",
        "storage",
        "recording",
        "database",
        "secrets",
        "auth",
        "ui",
        "service",
        "live",
        "clip",
        "recap",
        "mode",
        "analysis",
    ],
};

pub(super) const API: SectionKeys = SectionKeys {
    name: "api",
    keys: &[
        "listen",
        "allow_unspecified_bind",
        "allow_cgnat_bind",
        "tls_cert_file",
        "tls_key_file",
        "allowed_origins",
        "hsts_max_age_secs",
        "trusted_proxies",
        "event_ws_max_connections",
        "event_ws_per_principal",
        "max_downloads",
        "max_downloads_per_principal",
        "max_transfer_secs",
    ],
};

pub(super) const STORAGE: SectionKeys = SectionKeys {
    name: "storage",
    keys: &[
        "hot_root",
        "archive_root",
        "hot_min_free_percent",
        "archive_min_free_percent",
        "hot_max_age",
        "max_actions_per_tick",
    ],
};

pub(super) const RECORDING: SectionKeys = SectionKeys {
    name: "recording",
    keys: &["segment_target_secs"],
};

pub(super) const CLIP: SectionKeys = SectionKeys {
    name: "clip",
    keys: &[
        "max_concurrent",
        "max_concurrent_per_principal",
        "max_span_secs",
        "max_bytes",
        "max_fragments",
    ],
};

pub(super) const RECAP: SectionKeys = SectionKeys {
    name: "recap",
    keys: &["max_secs", "window_secs"],
};

pub(super) const DATABASE: SectionKeys = SectionKeys {
    name: "database",
    keys: &["path"],
};

pub(super) const SECRETS: SectionKeys = SectionKeys {
    name: "secrets",
    keys: &["key_file"],
};

pub(super) const AUTH: SectionKeys = SectionKeys {
    name: "auth",
    keys: &["session_idle_secs", "session_absolute_secs"],
};

pub(super) const UI: SectionKeys = SectionKeys {
    name: "ui",
    keys: &["assets_dir"],
};

pub(super) const SERVICE: SectionKeys = SectionKeys {
    name: "service",
    keys: &["environment"],
};

pub(super) const LIVE: SectionKeys = SectionKeys {
    name: "live",
    keys: &["local_networks", "max_media_streams_per_connection"],
};

pub(super) const MODE: SectionKeys = SectionKeys {
    name: "mode",
    keys: &["max"],
};

pub(super) const ANALYSIS: SectionKeys = SectionKeys {
    name: "analysis",
    keys: &["enabled"],
};

/// Every section the walker checks, the root excluded.
#[cfg(test)]
pub(super) const SECTIONS: &[&SectionKeys] = &[
    &API, &STORAGE, &RECORDING, &CLIP, &RECAP, &DATABASE, &SECRETS, &AUTH, &UI, &SERVICE, &LIVE,
    &MODE, &ANALYSIS,
];
