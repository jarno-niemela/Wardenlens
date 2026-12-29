//! The keys of the web front end: TLS (ADR 0009 section 8), the UI assets directory (ADR 0010
//! section 6), the service environment, session lifetimes, allowed origins and the two network
//! lists the client classifier reads. Parsing and validation only; no file is opened here.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use super::bind::{BindClass, classify};
use super::error::{ConfigError, ConflictKind};
use super::origin::{self, AllowedOrigin};
use super::warning::ConfigWarning;
use super::{keys, path, ranged, reject_unknown, required_str, section};
use crate::live::{ClassifierConfig, IpNet};

/// Most entries of `api.allowed_origins`.
pub const MAX_ALLOWED_ORIGINS: usize = 16;
/// Most entries of `api.trusted_proxies` and of `live.local_networks`.
pub const MAX_NETWORK_ENTRIES: usize = 64;
/// Default `api.hsts_max_age_secs` (one day, ADR 0009 section 8.7).
pub const DEFAULT_HSTS_MAX_AGE_SECS: i64 = 86_400;
/// Largest `api.hsts_max_age_secs` (one year).
pub const MAX_HSTS_MAX_AGE_SECS: i64 = 31_536_000;
/// Smallest `auth.session_idle_secs`.
pub const MIN_SESSION_IDLE_SECS: i64 = 600;
/// Largest `auth.session_idle_secs` (400 days, the longest a browser keeps a cookie).
pub const MAX_SESSION_IDLE_SECS: i64 = 34_560_000;
/// Default `auth.session_idle_secs` (400 days), before it is capped by a set absolute limit.
pub const DEFAULT_SESSION_IDLE_SECS: i64 = 34_560_000;
/// Smallest `auth.session_absolute_secs` other than 0.
pub const MIN_SESSION_ABSOLUTE_SECS: i64 = 3_600;
/// Largest `auth.session_absolute_secs` (400 days).
pub const MAX_SESSION_ABSOLUTE_SECS: i64 = 34_560_000;
/// Default `auth.session_absolute_secs`: 0, no absolute limit.
pub const DEFAULT_SESSION_ABSOLUTE_SECS: i64 = 0;

/// Smallest `api.event_ws_max_connections` (ADR 0007 section 9).
pub const MIN_EVENT_WS_MAX_CONNECTIONS: i64 = 1;
/// Largest `api.event_ws_max_connections`.
pub const MAX_EVENT_WS_MAX_CONNECTIONS: i64 = 64;
/// Default `api.event_ws_max_connections`.
pub const DEFAULT_EVENT_WS_MAX_CONNECTIONS: i64 = 16;
/// Smallest `api.event_ws_per_principal`.
pub const MIN_EVENT_WS_PER_PRINCIPAL: i64 = 1;
/// Largest `api.event_ws_per_principal`.
pub const MAX_EVENT_WS_PER_PRINCIPAL: i64 = 16;
/// The default `api.event_ws_per_principal` before it is capped by the global cap.
pub const DEFAULT_EVENT_WS_PER_PRINCIPAL: i64 = 4;

/// The `service.environment` value; it drives the UI badge and the ADR 0012/0013 defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Environment {
    /// The default.
    #[default]
    Production,
    /// A staging deployment.
    Staging,
}

/// A certificate chain file and its private key file, both absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TlsFiles {
    pub(super) cert: PathBuf,
    pub(super) key: PathBuf,
}

/// The validated web keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Web {
    pub(super) tls: Option<TlsFiles>,
    pub(super) allowed_origins: Vec<AllowedOrigin>,
    pub(super) hsts_max_age_secs: u32,
    pub(super) session_idle_secs: u32,
    pub(super) session_absolute_secs: u32,
    pub(super) session_limits_unset: bool,
    pub(super) assets_dir: Option<PathBuf>,
    pub(super) environment: Environment,
    pub(super) trusted_proxies: Vec<IpNet>,
    pub(super) local_networks: Vec<IpNet>,
    pub(super) event_ws_max_connections: u32,
    pub(super) event_ws_per_principal: u32,
    pub(super) warnings: Vec<ConfigWarning>,
}

/// The values of the other keys that the web keys are checked against.
pub(super) struct Context<'a> {
    pub(super) listen: SocketAddr,
    pub(super) hot_root: &'a Path,
    pub(super) archive_root: &'a Path,
    pub(super) database_path: &'a Path,
    pub(super) key_file: &'a Path,
}

/// Parses the web keys of `root` (and of its `[api]` table) and checks the listener against them.
pub(super) fn parse(root: &Table, api: &Table, ctx: &Context<'_>) -> Result<Web, ConfigError> {
    let auth = section(root, "auth")?;
    let ui = section(root, "ui")?;
    let service = section(root, "service")?;
    let live = section(root, "live")?;
    reject_unknown(auth, &keys::AUTH)?;
    reject_unknown(ui, &keys::UI)?;
    reject_unknown(service, &keys::SERVICE)?;
    reject_unknown(live, &keys::LIVE)?;

    let tls = tls_files(api)?;
    let allowed_origins = origins(api)?;
    let hsts_max_age_secs = ranged(
        api,
        "hsts_max_age_secs",
        "api.hsts_max_age_secs",
        0,
        MAX_HSTS_MAX_AGE_SECS,
        DEFAULT_HSTS_MAX_AGE_SECS,
    )?;
    let (session_idle_secs, session_absolute_secs) = session_limits(auth)?;
    let session_limits_unset =
        auth.get(SESSION_IDLE).is_none() && auth.get(SESSION_ABSOLUTE).is_none();
    let assets_dir = assets_dir(ui, ctx)?;
    let environment = environment(service)?;
    check_tls_rules(ctx.listen, tls.as_ref(), &allowed_origins)?;

    let (event_ws_max_connections, event_ws_per_principal) = event_ws_caps(api)?;

    let mut warnings = Vec::new();
    let trusted_proxies = networks(api, "trusted_proxies", "api.trusted_proxies", &mut warnings)?;
    let local_networks = match live.get("local_networks") {
        None => ClassifierConfig::default().local_networks,
        Some(_) => networks(live, "local_networks", "live.local_networks", &mut warnings)?,
    };
    Ok(Web {
        tls,
        allowed_origins,
        hsts_max_age_secs,
        session_idle_secs,
        session_absolute_secs,
        session_limits_unset,
        assets_dir,
        environment,
        trusted_proxies,
        local_networks,
        event_ws_max_connections,
        event_ws_per_principal,
        warnings,
    })
}

const SESSION_IDLE: &str = "session_idle_secs";
const SESSION_ABSOLUTE: &str = "session_absolute_secs";

/// The range error of a key that also takes 0.
fn or_zero(e: ConfigError) -> ConfigError {
    match e {
        ConfigError::OutOfRange { key, min, max } => {
            ConfigError::NotZeroOrInRange { key, min, max }
        }
        other => other,
    }
}

/// `auth.session_idle_secs` and `auth.session_absolute_secs` (ADR 0020 section 1). An absolute of
/// 0 is "no absolute limit". The idle default is `min(400 days, absolute)`, so a config that sets
/// only the absolute limit still starts; an explicit idle above it is refused.
fn session_limits(auth: &Table) -> Result<(u32, u32), ConfigError> {
    let absolute = match auth.get(SESSION_ABSOLUTE) {
        None | Some(Value::Integer(DEFAULT_SESSION_ABSOLUTE_SECS)) => 0,
        Some(_) => ranged(
            auth,
            SESSION_ABSOLUTE,
            "auth.session_absolute_secs",
            MIN_SESSION_ABSOLUTE_SECS,
            MAX_SESSION_ABSOLUTE_SECS,
            DEFAULT_SESSION_ABSOLUTE_SECS,
        )
        .map_err(or_zero)?,
    };
    let idle_default = match absolute {
        0 => DEFAULT_SESSION_IDLE_SECS,
        limit => DEFAULT_SESSION_IDLE_SECS.min(i64::from(limit)),
    };
    let idle = ranged(
        auth,
        SESSION_IDLE,
        "auth.session_idle_secs",
        MIN_SESSION_IDLE_SECS,
        MAX_SESSION_IDLE_SECS,
        idle_default,
    )?;
    if absolute != 0 && idle > absolute {
        return Err(ConfigError::SessionIdleAboveAbsolute);
    }
    Ok((idle, absolute))
}

/// `api.event_ws_max_connections` and `api.event_ws_per_principal` (ADR 0007 section 9). The
/// per-principal default is `min(4, max)`, so a small global cap alone never trips the rule; an
/// explicit per-principal value above the global cap could never be reached and is refused, not
/// clamped.
fn event_ws_caps(api: &Table) -> Result<(u32, u32), ConfigError> {
    let max = ranged(
        api,
        "event_ws_max_connections",
        "api.event_ws_max_connections",
        MIN_EVENT_WS_MAX_CONNECTIONS,
        MAX_EVENT_WS_MAX_CONNECTIONS,
        DEFAULT_EVENT_WS_MAX_CONNECTIONS,
    )?;
    let default_per = DEFAULT_EVENT_WS_PER_PRINCIPAL.min(i64::from(max));
    let per = ranged(
        api,
        "event_ws_per_principal",
        "api.event_ws_per_principal",
        MIN_EVENT_WS_PER_PRINCIPAL,
        MAX_EVENT_WS_PER_PRINCIPAL,
        default_per,
    )?;
    if per > max {
        return Err(ConfigError::EventWsPerPrincipalAboveMax);
    }
    Ok((max, per))
}

/// Both TLS files or neither (ADR 0009 section 8.2).
fn tls_files(api: &Table) -> Result<Option<TlsFiles>, ConfigError> {
    const CERT: &str = "api.tls_cert_file";
    const KEY: &str = "api.tls_key_file";
    let optional = |name: &str, key: &'static str| -> Result<Option<PathBuf>, ConfigError> {
        api.get(name).map(|_| path(api, name, key)).transpose()
    };
    match (
        optional("tls_cert_file", CERT)?,
        optional("tls_key_file", KEY)?,
    ) {
        (None, None) => Ok(None),
        (Some(cert), Some(key)) => Ok(Some(TlsFiles { cert, key })),
        (Some(_), None) => Err(ConfigError::TlsFilesUnpaired {
            set: CERT,
            missing: KEY,
        }),
        (None, Some(_)) => Err(ConfigError::TlsFilesUnpaired {
            set: KEY,
            missing: CERT,
        }),
    }
}

/// The mandatory-TLS rule of section 8.1 and the wildcard rule of section 8.2, layered under the
/// bind classes.
fn check_tls_rules(
    listen: SocketAddr,
    tls: Option<&TlsFiles>,
    origins: &[AllowedOrigin],
) -> Result<(), ConfigError> {
    let class = classify(listen.ip());
    if class != BindClass::Loopback && tls.is_none() {
        return Err(ConfigError::TlsRequired);
    }
    if class == BindClass::Unspecified && origins.is_empty() {
        return Err(ConfigError::WildcardNeedsOrigins);
    }
    Ok(())
}

fn origins(api: &Table) -> Result<Vec<AllowedOrigin>, ConfigError> {
    const KEY: &str = "api.allowed_origins";
    let items = match api.get("allowed_origins") {
        None => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(ConfigError::WrongType { key: KEY }),
    };
    if items.len() > MAX_ALLOWED_ORIGINS {
        return Err(ConfigError::TooMany {
            key: KEY,
            max: MAX_ALLOWED_ORIGINS,
        });
    }
    let mut out: Vec<AllowedOrigin> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let Value::String(text) = item else {
            return Err(ConfigError::WrongType { key: KEY });
        };
        let entry = i.saturating_add(1);
        let parsed = origin::parse(text).map_err(|reason| ConfigError::Origin { entry, reason })?;
        if out.contains(&parsed) {
            return Err(ConfigError::Origin {
                entry,
                reason: super::error::OriginProblem::Duplicate,
            });
        }
        out.push(parsed);
    }
    Ok(out)
}

/// A list of networks; entries that parse but say less than they seem to are warned about.
fn networks(
    t: &Table,
    name: &str,
    key: &'static str,
    warnings: &mut Vec<ConfigWarning>,
) -> Result<Vec<IpNet>, ConfigError> {
    let items = match t.get(name) {
        None => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(ConfigError::WrongType { key }),
    };
    if items.len() > MAX_NETWORK_ENTRIES {
        return Err(ConfigError::TooMany {
            key,
            max: MAX_NETWORK_ENTRIES,
        });
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let Value::String(text) = item else {
            return Err(ConfigError::WrongType { key });
        };
        let entry = i.saturating_add(1);
        let (net, notes) = IpNet::parse_noting(text).map_err(|reason| ConfigError::Network {
            key,
            entry,
            reason,
        })?;
        if notes.host_bits_set {
            warnings.push(ConfigWarning::NetworkHostBitsSet { key, entry });
        }
        if notes.covers_mapped_range {
            warnings.push(ConfigWarning::NetworkNeverMatchesIpv4 { key, entry });
        }
        out.push(net);
    }
    Ok(out)
}

/// `ui.assets_dir`: absolute, canonical, and not equal to or inside a storage root, the database
/// directory or the secrets directory (ADR 0010 section 6).
fn assets_dir(ui: &Table, ctx: &Context<'_>) -> Result<Option<PathBuf>, ConfigError> {
    const KEY: &str = "ui.assets_dir";
    if ui.get("assets_dir").is_none() {
        return Ok(None);
    }
    let dir = path(ui, "assets_dir", KEY)?;
    let guarded = [
        ("storage.hot_root", Some(ctx.hot_root)),
        ("storage.archive_root", Some(ctx.archive_root)),
        ("database.path", ctx.database_path.parent()),
        ("secrets.key_file", ctx.key_file.parent()),
    ];
    for (other, guard) in guarded {
        let Some(guard) = guard else { continue };
        let reason = if dir == guard {
            ConflictKind::Same
        } else if dir.starts_with(guard) {
            ConflictKind::Nested
        } else {
            continue;
        };
        return Err(ConfigError::Conflict {
            key: KEY,
            other,
            reason,
        });
    }
    Ok(Some(dir))
}

fn environment(service: &Table) -> Result<Environment, ConfigError> {
    match service.get("environment") {
        None => Ok(Environment::default()),
        Some(_) => match required_str(service, "environment", "service.environment")? {
            "production" => Ok(Environment::Production),
            "staging" => Ok(Environment::Staging),
            _ => Err(ConfigError::UnknownEnvironment),
        },
    }
}
