//! The static service config (`wardenlens.toml`), parsed from a string and validated (#47).
//!
//! Parsing is pure: reading the file is the CLI's job. The parser walks a generic toml table
//! instead of deriving `Deserialize`, because serde's and toml's error messages quote the input,
//! and a config can sit next to secrets (SEC-6). Every error is a [`ConfigError`] built from
//! `'static` key names and reason codes only.
//!
//! # Keys
//! | key | default | rule |
//! |---|---|---|
//! | `api.listen` | required | LAN-only, see [`bind`] |
//! | `api.allow_unspecified_bind` | `false` | permits `0.0.0.0`, `::`, `::ffff:0.0.0.0` |
//! | `api.allow_cgnat_bind` | `false` | permits `100.64.0.0/10` |
//! | `storage.hot_root`, `storage.archive_root` | required | absolute, canonical, not nested |
//! | `storage.hot_min_free_percent`, `storage.archive_min_free_percent` | 25 | 0-90 |
//! | `storage.hot_max_age` | 43200 | seconds, 60-604800 |
//! | `storage.max_actions_per_tick` | 64 | 1-1024 |
//! | `recording.segment_target_secs` | 60 | 10-290 |
//! | `database.path`, `secrets.key_file` | required | absolute, canonical, outside both roots |
//! | `api.tls_cert_file`, `api.tls_key_file` | unset | absolute; both or neither; required unless `api.listen` is loopback |
//! | `api.allowed_origins` | `[]` | at most 16 `scheme://host[:port]`, see [`AllowedOrigin`]; needed for a wildcard TLS listener |
//! | `api.hsts_max_age_secs` | 86400 | 0-31536000 |
//! | `api.event_ws_max_connections` | 16 | 1-64 (ADR 0007 section 9) |
//! | `api.event_ws_per_principal` | `min(4, api.event_ws_max_connections)` | 1-16, at most `api.event_ws_max_connections` |
//! | `api.trusted_proxies`, `live.local_networks` | `[]`, classifier default | at most 64 `addr/prefix`; odd entries warn, see [`ConfigWarning`] |
//! | `api.max_downloads`, `api.max_downloads_per_principal` | 8, `min(4, total)` | 1-32, 1-16 (per principal at most the total) |
//! | `api.max_transfer_secs` | 3600 | 60-3600 |
//! | `clip.max_concurrent`, `clip.max_concurrent_per_principal` | 4, `min(2, total)` | 1-8, 1-4 (per principal at most the total) |
//! | `clip.max_span_secs`, `clip.max_bytes`, `clip.max_fragments` | 300, 536870912, 20000 | 10-900, 16 MiB-2 GiB, 1000-100000 |
//! | `recap.max_secs`, `recap.window_secs` | 30, 600 | 5-120, 60-3600 |
//! | `live.max_media_streams_per_connection` | 12 | 3-12 (live, clips, recaps and downloads on one connection) |
//! | `auth.session_idle_secs`, `auth.session_absolute_secs` | 34560000, 0 (no absolute limit) | 600-34560000, 0 or 3600-34560000, idle at most a non-zero absolute; a set absolute also caps the idle default |
//! | `ui.assets_dir` | unset (no UI) | absolute, canonical, not equal to or inside a root, the database directory or the secrets directory |
//! | `service.environment` | `production` | `production` or `staging` |
//! | `analysis.enabled` | `true` | the video analysis (ADR 0017 section 9); `false` opens no sub session and starts no decoder |
//!
//! # Docker
//! On Docker's default bridge network the process must listen on all container interfaces, so the
//! container config sets `api.listen = "0.0.0.0:<port>"` together with
//! `api.allow_unspecified_bind = true`, and the compose file publishes the port on `127.0.0.1`
//! by default or on a host LAN address named in `.env`; the listener is HTTPS (see `docs/deploy.md`,
//! TLS). With `network_mode: host` use a specific LAN address and leave the flag `false`.
//!
//! # Paths
//! A path is accepted only in one canonical lexical form: it starts with `/`, has no empty
//! component (`//`), no trailing slash, no `.` or `..` component, no control or invisible character (`char::is_control` or [`crate::text::is_invisible`], the
//! one rule shared with the vault and the display names; so a printed path cannot be spoofed
//! with a bidi override or a separator) and is at
//! most 4096 bytes. Refusing instead of normalising means the nesting check below cannot be
//! fooled by `/srv/a/../b`. The comparison is lexical (core does no I/O), so symlinks and bind
//! mounts are not resolved here; the storage adapter must check the real volumes at startup.
//! `database.path` and `secrets.key_file` must not equal or lie inside either recording root,
//! because the planner moves and deletes files under the roots and a database or key there would
//! be exposed to that.

pub mod bind;
mod error;
mod gate;
mod keys;
mod limits;
mod origin;
mod paths;
mod warning;
mod web;

#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod limits_tests;
#[cfg(test)]
mod net_tests;
#[cfg(test)]
mod origin_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod web_tests;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use crate::recording::SegmentConfig;
use crate::storage::{MinFreePercent, Policy};
use crate::time::DurationMs;

use crate::live::{ClipLimits, IpNet, LiveLimits};
use crate::mode::Mode;
pub use bind::{BindClass, BindError};
pub use error::{ConfigError, ConflictKind, ListenProblem, OriginProblem, PathProblem};
pub use gate::{MODE_GATED_KEYS, NO_EGRESS_KEYS};
pub use origin::AllowedOrigin;
pub use warning::ConfigWarning;
pub use web::{
    DEFAULT_EVENT_WS_MAX_CONNECTIONS, DEFAULT_EVENT_WS_PER_PRINCIPAL, DEFAULT_HSTS_MAX_AGE_SECS,
    DEFAULT_SESSION_ABSOLUTE_SECS, DEFAULT_SESSION_IDLE_SECS, Environment, MAX_ALLOWED_ORIGINS,
    MAX_EVENT_WS_MAX_CONNECTIONS, MAX_EVENT_WS_PER_PRINCIPAL, MAX_HSTS_MAX_AGE_SECS,
    MAX_NETWORK_ENTRIES, MAX_SESSION_ABSOLUTE_SECS, MAX_SESSION_IDLE_SECS,
    MIN_EVENT_WS_MAX_CONNECTIONS, MIN_EVENT_WS_PER_PRINCIPAL, MIN_SESSION_ABSOLUTE_SECS,
    MIN_SESSION_IDLE_SECS,
};

/// Largest accepted config, bytes (SEC-2). Checked before parsing.
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;

/// Smallest `storage.hot_max_age`, seconds.
pub const MIN_HOT_MAX_AGE_SECS: i64 = 60;
/// Largest `storage.hot_max_age`, seconds (7 days).
pub const MAX_HOT_MAX_AGE_SECS: i64 = 7 * 24 * 3600;
/// Default `storage.hot_max_age`, seconds (12 h, ADR 0005).
pub const DEFAULT_HOT_MAX_AGE_SECS: i64 = 12 * 3600;
/// Smallest `storage.max_actions_per_tick`.
pub const MIN_ACTIONS_PER_TICK: i64 = 1;
/// Largest `storage.max_actions_per_tick`.
pub const MAX_ACTIONS_PER_TICK: i64 = 1024;
/// Default `storage.max_actions_per_tick` (ADR 0005).
pub const DEFAULT_ACTIONS_PER_TICK: u32 = 64;
/// Default `recording.segment_target_secs` (ADR 0005).
pub const DEFAULT_SEGMENT_TARGET_SECS: u32 = 60;

/// A validated service config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    listen: SocketAddr,
    allow_unspecified_bind: bool,
    allow_cgnat_bind: bool,
    hot_root: PathBuf,
    archive_root: PathBuf,
    hot_min_free: MinFreePercent,
    archive_min_free: MinFreePercent,
    hot_max_age_secs: u32,
    max_actions_per_tick: u32,
    segment_target_secs: u32,
    database_path: PathBuf,
    key_file: PathBuf,
    web: web::Web,
    limits: limits::Limits,
    mode_max: Mode,
    analysis_enabled: bool,
}

impl Config {
    /// Parses and validates a config.
    ///
    /// # Errors
    /// [`ConfigError`]; see its variants. Nothing in the error repeats input text.
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigError> {
        if text.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge {
                len: text.len(),
                max: MAX_CONFIG_BYTES,
            });
        }
        let root = parse_table(text)?;
        let [api, storage, recording, database, secrets] = sections(&root)?;
        let allow_unspecified_bind =
            boolean(api, "allow_unspecified_bind", "api.allow_unspecified_bind")?;
        let allow_cgnat_bind = boolean(api, "allow_cgnat_bind", "api.allow_cgnat_bind")?;
        let listen = listen(api, allow_unspecified_bind, allow_cgnat_bind)?;

        let hot_root = path(storage, "hot_root", "storage.hot_root")?;
        let archive_root = path(storage, "archive_root", "storage.archive_root")?;
        let database_path = path(database, "path", "database.path")?;
        let key_file = path(secrets, "key_file", "secrets.key_file")?;
        check_layout(&hot_root, &archive_root, &database_path, &key_file)?;

        let [hot_min_free, archive_min_free] = floors(storage)?;
        let hot_max_age_secs = ranged(
            storage,
            "hot_max_age",
            "storage.hot_max_age",
            MIN_HOT_MAX_AGE_SECS,
            MAX_HOT_MAX_AGE_SECS,
            DEFAULT_HOT_MAX_AGE_SECS,
        )?;
        let max_actions_per_tick = ranged(
            storage,
            "max_actions_per_tick",
            "storage.max_actions_per_tick",
            MIN_ACTIONS_PER_TICK,
            MAX_ACTIONS_PER_TICK,
            i64::from(DEFAULT_ACTIONS_PER_TICK),
        )?;
        let segment_target_secs = ranged(
            recording,
            "segment_target_secs",
            "recording.segment_target_secs",
            i64::from(SegmentConfig::MIN_TARGET_SECS),
            i64::from(SegmentConfig::MAX_TARGET_SECS),
            i64::from(DEFAULT_SEGMENT_TARGET_SECS),
        )?;
        let web = web::parse(
            &root,
            api,
            &web::Context {
                listen,
                hot_root: &hot_root,
                archive_root: &archive_root,
                database_path: &database_path,
                key_file: &key_file,
            },
        )?;
        let limits = limits::parse(&root, web.event_ws_max_connections)?;

        Ok(Self {
            listen,
            allow_unspecified_bind,
            allow_cgnat_bind,
            hot_root,
            archive_root,
            hot_min_free,
            archive_min_free,
            hot_max_age_secs,
            max_actions_per_tick,
            segment_target_secs,
            database_path,
            key_file,
            web,
            limits,
            mode_max: gate::parse_ceiling(&root)?,
            analysis_enabled: analysis_enabled(&root)?,
        })
    }

    /// `mode.max`: the most the deployment may ever run in; `privacy` when absent (ADR 0014
    /// section 5).
    #[must_use]
    pub const fn mode_ceiling(&self) -> Mode {
        self.mode_max
    }

    /// Validates the config against the effective mode (ADR 0014 section 6): a key in
    /// [`MODE_GATED_KEYS`] set to anything but its off value is refused below its mode. The
    /// first offending row, in table order, is reported; the error names the key and the modes,
    /// never the value.
    ///
    /// # Errors
    /// [`ConfigError::NeedsMode`].
    pub fn check_mode(&self, effective: Mode) -> Result<(), ConfigError> {
        gate::first_refusal(MODE_GATED_KEYS, |k| self.gated_value_set(k), effective)
    }

    /// Whether a [`MODE_GATED_KEYS`] key holds a non-off value. No gated key is accepted by the
    /// parser yet, so none can be set; the `gate_tests` tripwire fails when one becomes
    /// acceptable, and its author wires it here.
    #[expect(
        clippy::unused_self,
        reason = "reads values once a gated key is parsed; signature fixed now"
    )]
    const fn gated_value_set(&self, _key: &str) -> bool {
        false
    }

    /// `analysis.enabled`: whether the sub stream of each camera is analysed. It is the only key
    /// of the analysis; every other value is a constant of ADR 0017.
    #[must_use]
    pub const fn analysis_enabled(&self) -> bool {
        self.analysis_enabled
    }

    /// The address the API listens on; already checked by [`bind::check_bind`].
    #[must_use]
    pub const fn listen(&self) -> SocketAddr {
        self.listen
    }

    /// Whether `api.allow_unspecified_bind` is set.
    #[must_use]
    pub const fn allow_unspecified_bind(&self) -> bool {
        self.allow_unspecified_bind
    }

    /// Whether `api.allow_cgnat_bind` is set.
    #[must_use]
    pub const fn allow_cgnat_bind(&self) -> bool {
        self.allow_cgnat_bind
    }

    /// Root of the hot volume.
    #[must_use]
    pub fn hot_root(&self) -> &Path {
        &self.hot_root
    }

    /// Root of the archive volume.
    #[must_use]
    pub fn archive_root(&self) -> &Path {
        &self.archive_root
    }

    /// Path of the index database.
    #[must_use]
    pub fn database_path(&self) -> &Path {
        &self.database_path
    }

    /// Path of the secrets key file.
    #[must_use]
    pub fn key_file(&self) -> &Path {
        &self.key_file
    }

    /// Segment target, seconds, within the segmenter's accepted range.
    #[must_use]
    pub const fn segment_target_secs(&self) -> u32 {
        self.segment_target_secs
    }

    /// At most this many actions run per storage tick.
    #[must_use]
    pub const fn max_actions_per_tick(&self) -> u32 {
        self.max_actions_per_tick
    }

    /// The TLS certificate chain file and private key file, set together or not at all.
    #[must_use]
    pub fn tls_files(&self) -> Option<(&Path, &Path)> {
        self.web
            .tls
            .as_ref()
            .map(|t| (t.cert.as_path(), t.key.as_path()))
    }

    /// `api.allowed_origins`, validated and normalised, in file order.
    #[must_use]
    pub fn allowed_origins(&self) -> &[AllowedOrigin] {
        &self.web.allowed_origins
    }

    /// `api.hsts_max_age_secs`.
    #[must_use]
    pub const fn hsts_max_age_secs(&self) -> u32 {
        self.web.hsts_max_age_secs
    }

    /// `auth.session_idle_secs`; never above a non-zero [`Self::session_absolute_secs`].
    #[must_use]
    pub const fn session_idle_secs(&self) -> u32 {
        self.web.session_idle_secs
    }

    /// `auth.session_absolute_secs`; 0 is "no absolute limit".
    #[must_use]
    pub const fn session_absolute_secs(&self) -> u32 {
        self.web.session_absolute_secs
    }

    /// Neither session key is set, so the defaults apply. The start of the service then ends the
    /// sessions that the former 12 h idle default had already ended (ADR 0020 section 1).
    #[must_use]
    pub const fn session_limits_unset(&self) -> bool {
        self.web.session_limits_unset
    }

    /// `ui.assets_dir`; `None` means the UI is disabled.
    #[must_use]
    pub fn assets_dir(&self) -> Option<&Path> {
        self.web.assets_dir.as_deref()
    }

    /// `service.environment`.
    #[must_use]
    pub const fn environment(&self) -> Environment {
        self.web.environment
    }

    /// `api.trusted_proxies`; empty by default.
    #[must_use]
    pub fn trusted_proxies(&self) -> &[IpNet] {
        &self.web.trusted_proxies
    }

    /// `live.local_networks`; the classifier default when the key is absent.
    #[must_use]
    pub fn local_networks(&self) -> &[IpNet] {
        &self.web.local_networks
    }

    /// `api.event_ws_max_connections`: the most event sockets open at once (1 to 64, default 16).
    #[must_use]
    pub const fn event_ws_max_connections(&self) -> u32 {
        self.web.event_ws_max_connections
    }

    /// `api.event_ws_per_principal`: the most event sockets one principal may hold (1 to 16,
    /// default `min(4, api.event_ws_max_connections)`); never above the global cap.
    #[must_use]
    pub const fn event_ws_per_principal(&self) -> u32 {
        self.web.event_ws_per_principal
    }

    /// The validated live, download, clip and transfer limits (`api.max_downloads*`,
    /// `api.max_transfer_secs`, `clip.max_concurrent*`, `live.max_media_streams_per_connection`
    /// and the live defaults): the one value live and the transfer routes read, so they share one
    /// per-connection media budget (#598).
    #[must_use]
    pub const fn live_limits(&self) -> LiveLimits {
        self.limits.live
    }

    /// The validated `clip.*` and `recap.*` caps.
    #[must_use]
    pub const fn clip_limits(&self) -> ClipLimits {
        self.limits.clip
    }

    /// Whether the TLS files are set (the listener serves TLS).
    #[must_use]
    pub const fn has_tls(&self) -> bool {
        self.web.tls.is_some()
    }

    /// ADR 0009 section 8.7: the listener has TLS, or `api.allowed_origins` has an https entry.
    /// Computed from the config alone, never from a peer address or from loopback-ness.
    #[must_use]
    pub fn secure_origin(&self) -> bool {
        self.has_tls() || self.web.allowed_origins.iter().any(AllowedOrigin::is_https)
    }

    /// What loaded but probably does not say what the operator meant, for the shell to log.
    #[must_use]
    pub fn warnings(&self) -> &[ConfigWarning] {
        &self.web.warnings
    }

    /// The planner policy: both floors and the hot max age; the emergency reserve keeps its
    /// default.
    #[must_use]
    pub fn storage_policy(&self) -> Policy {
        Policy {
            hot_min_free: self.hot_min_free,
            archive_min_free: self.archive_min_free,
            hot_max_age: DurationMs::from_secs(u64::from(self.hot_max_age_secs)),
            ..Policy::default()
        }
    }
}

fn reject_unknown(table: &Table, known: &keys::SectionKeys) -> Result<(), ConfigError> {
    if table.keys().all(|k| known.keys.contains(&k.as_str())) {
        Ok(())
    } else {
        Err(ConfigError::UnknownKey {
            section: known.name,
        })
    }
}

fn parse_table(text: &str) -> Result<Table, ConfigError> {
    text.parse().map_err(|e: toml::de::Error| {
        let line = e.span().map(|span| {
            let upto = text.get(..span.start).unwrap_or_default();
            upto.bytes()
                .filter(|b| *b == b'\n')
                .count()
                .saturating_add(1)
        });
        ConfigError::Syntax { line }
    })
}

/// The five sections, after refusing unknown keys at the top level and inside each section.
fn sections(root: &Table) -> Result<[&Table; 5], ConfigError> {
    reject_unknown(root, &keys::ROOT)?;
    let api = section(root, "api")?;
    let storage = section(root, "storage")?;
    let recording = section(root, "recording")?;
    let database = section(root, "database")?;
    let secrets = section(root, "secrets")?;
    reject_unknown(api, &keys::API)?;
    reject_unknown(storage, &keys::STORAGE)?;
    reject_unknown(recording, &keys::RECORDING)?;
    reject_unknown(section(root, "clip")?, &keys::CLIP)?;
    reject_unknown(section(root, "recap")?, &keys::RECAP)?;
    reject_unknown(database, &keys::DATABASE)?;
    reject_unknown(secrets, &keys::SECRETS)?;
    Ok([api, storage, recording, database, secrets])
}

/// A section table; an absent section is empty so its own missing keys are reported by name.
fn section<'a>(parent: &'a Table, name: &'static str) -> Result<&'a Table, ConfigError> {
    static EMPTY: std::sync::LazyLock<Table> = std::sync::LazyLock::new(Table::new);
    match parent.get(name) {
        None => Ok(&EMPTY),
        Some(Value::Table(t)) => Ok(t),
        Some(_) => Err(ConfigError::WrongType { key: name }),
    }
}

fn analysis_enabled(root: &Table) -> Result<bool, ConfigError> {
    let analysis = section(root, "analysis")?;
    reject_unknown(analysis, &keys::ANALYSIS)?;
    boolean_or(analysis, "enabled", "analysis.enabled", true)
}

/// A flag that is off when it is absent.
fn boolean(t: &Table, name: &str, key: &'static str) -> Result<bool, ConfigError> {
    boolean_or(t, name, key, false)
}

fn boolean_or(
    t: &Table,
    name: &str,
    key: &'static str,
    default: bool,
) -> Result<bool, ConfigError> {
    match t.get(name) {
        None => Ok(default),
        Some(Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(ConfigError::WrongType { key }),
    }
}

fn required_str<'a>(t: &'a Table, name: &str, key: &'static str) -> Result<&'a str, ConfigError> {
    match t.get(name) {
        None => Err(ConfigError::Missing { key }),
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(ConfigError::WrongType { key }),
    }
}

fn listen(t: &Table, unspec: bool, cgnat: bool) -> Result<SocketAddr, ConfigError> {
    let text = required_str(t, "listen", "api.listen")?;
    let addr: SocketAddr = text.parse().map_err(|_| ConfigError::Listen {
        reason: ListenProblem::NotSocketAddr,
    })?;
    bind::check_bind(addr, unspec, cgnat).map_err(|e| ConfigError::Listen {
        reason: ListenProblem::Bind(e),
    })?;
    Ok(addr)
}

fn path(t: &Table, name: &str, key: &'static str) -> Result<PathBuf, ConfigError> {
    let text = required_str(t, name, key)?;
    paths::validate(text).map_err(|reason| ConfigError::Path { key, reason })?;
    Ok(PathBuf::from(text))
}

/// Integer in `min..=max`, or `default` when absent. The result is within `u32` because every
/// caller's range is.
fn ranged(
    t: &Table,
    name: &str,
    key: &'static str,
    min: i64,
    max: i64,
    default: i64,
) -> Result<u32, ConfigError> {
    let value = match t.get(name) {
        None => default,
        Some(Value::Integer(i)) => *i,
        Some(_) => return Err(ConfigError::WrongType { key }),
    };
    if !(min..=max).contains(&value) {
        return Err(ConfigError::OutOfRange { key, min, max });
    }
    u32::try_from(value).map_err(|_| ConfigError::OutOfRange { key, min, max })
}

/// The least free space of the hot and of the archive volume.
fn floors(storage: &Table) -> Result<[MinFreePercent; 2], ConfigError> {
    Ok([
        min_free(
            storage,
            "hot_min_free_percent",
            "storage.hot_min_free_percent",
        )?,
        min_free(
            storage,
            "archive_min_free_percent",
            "storage.archive_min_free_percent",
        )?,
    ])
}

fn min_free(t: &Table, name: &str, key: &'static str) -> Result<MinFreePercent, ConfigError> {
    let max = i64::from(MinFreePercent::MAX);
    let default = i64::from(MinFreePercent::default().get());
    let value = ranged(t, name, key, 0, max, default)?;
    u8::try_from(value)
        .ok()
        .and_then(|v| MinFreePercent::new(v).ok())
        .ok_or(ConfigError::OutOfRange { key, min: 0, max })
}

fn relation(a: &Path, b: &Path) -> Option<ConflictKind> {
    if a == b {
        Some(ConflictKind::Same)
    } else if a.starts_with(b) || b.starts_with(a) {
        Some(ConflictKind::Nested)
    } else {
        None
    }
}

/// The roots must not collide; a file path must not collide with a root or with the other file.
fn check_layout(hot: &Path, archive: &Path, db: &Path, key_file: &Path) -> Result<(), ConfigError> {
    let conflict = |key, other, reason| Err(ConfigError::Conflict { key, other, reason });
    if let Some(reason) = relation(hot, archive) {
        return conflict("storage.hot_root", "storage.archive_root", reason);
    }
    let files = [("database.path", db), ("secrets.key_file", key_file)];
    let roots = [("storage.hot_root", hot), ("storage.archive_root", archive)];
    for (key, file) in files {
        for (other, root) in roots {
            if let Some(reason) = relation(file, root) {
                return conflict(key, other, reason);
            }
        }
    }
    if db == key_file {
        return conflict("secrets.key_file", "database.path", ConflictKind::Same);
    }
    Ok(())
}
