//! The session routes of `serve` (#447, ADR 0009): the per-install CSRF key, the allowed `Origin`
//! set and the cookie settings, all fixed once at start-up from the configuration and the
//! listener.
//!
//! **A damaged `auth_keys` never stops the service.** The key is created on the first start and
//! read on every start ([`load_csrf_key`]). When that fails (a corrupt row, an unavailable random
//! source, a locked database) one `error` line with a fixed reason code is logged, no key
//! material in it, and the service runs with [`Sessions::Unavailable`]: the cookie routes answer
//! `503`, the bearer-token API and the recording are untouched.

use wardenlens_api::{CsrfKey as ApiCsrfKey, SessionConfig, SessionSetupError};
use wardenlens_core::config::{AllowedOrigin, Config, Environment};
use wardenlens_core::session::SessionLimits;
use wardenlens_core::time::{Timestamp, UnixMs};
use wardenlens_index::{CsrfKey, Index, IndexError, OldSessions};

use std::net::{IpAddr, SocketAddr};

/// Why the session routes cannot be served. Each variant is one fixed reason code; none carries
/// a value read from the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyError {
    /// The operating system's random source failed on first start.
    RandomUnavailable,
    /// The `auth_keys` row is not a valid key.
    Corrupt,
    /// The database stayed locked past the busy timeout.
    Busy,
    /// Any other failure of the store.
    Store,
    /// No row after `ensure_auth_keys` (cannot happen unless the row vanished between the calls).
    Missing,
    /// The Argon2 hasher could not make the start-up dummy hash.
    HasherUnavailable,
    /// The session limits could not be applied to the stored sessions: the database stayed locked.
    SessionsBusy,
    /// The session limits could not be applied to the stored sessions: any other store failure.
    SessionsStore,
    /// The configured session limits are outside the core's ranges (the config check makes this
    /// unreachable; checked again here so the routes can never run with unchecked limits).
    Limits,
}

impl KeyError {
    /// The fixed code that is logged.
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::RandomUnavailable => "random_unavailable",
            Self::Corrupt => "auth_keys_corrupt",
            Self::Busy => "auth_keys_busy",
            Self::Store => "auth_keys_unreadable",
            Self::Missing => "auth_keys_missing",
            Self::SessionsBusy => "sessions_busy",
            Self::SessionsStore => "sessions_not_updated",
            Self::Limits => "session_limits_invalid",
            Self::HasherUnavailable => "hasher_unavailable",
        }
    }
}

impl From<SessionSetupError> for KeyError {
    fn from(e: SessionSetupError) -> Self {
        match e {
            SessionSetupError::Random => Self::RandomUnavailable,
            SessionSetupError::Hasher => Self::HasherUnavailable,
        }
    }
}

/// The one `error` line of a service whose session routes are disabled: a fixed code only, never
/// the text of an underlying error. Nothing tries again while the service runs.
pub(super) fn log_disabled(e: KeyError) {
    tracing::error!(
        reason = e.code(),
        "session routes are disabled and answer 503 until the service is restarted; \
         recording and the token API continue"
    );
}

impl From<&IndexError> for KeyError {
    fn from(e: &IndexError) -> Self {
        match e {
            IndexError::RandomUnavailable => Self::RandomUnavailable,
            IndexError::CorruptAuthRow { .. } => Self::Corrupt,
            IndexError::Busy { .. } => Self::Busy,
            _ => Self::Store,
        }
    }
}

/// What a start does in the index for the session routes: the key, then the configured limits on
/// the stored sessions. Blocking.
pub(super) fn start(
    index: &mut Index,
    config: &Config,
    now: Timestamp,
) -> Result<CsrfKey, KeyError> {
    let key = load_csrf_key(index)?;
    apply_limits(index, config, now)?;
    Ok(key)
}

/// Creates the CSRF key on the first start and reads it. Blocking.
pub(super) fn load_csrf_key(index: &mut Index) -> Result<CsrfKey, KeyError> {
    index.ensure_auth_keys().map_err(|e| KeyError::from(&e))?;
    index
        .csrf_key()
        .map_err(|e| KeyError::from(&e))?
        .ok_or(KeyError::Missing)
}

fn configured_limits(config: &Config) -> Result<SessionLimits, KeyError> {
    SessionLimits::new(
        u64::from(config.session_idle_secs()),
        u64::from(config.session_absolute_secs()),
    )
    .map_err(|_| KeyError::Limits)
}

fn limits_error(e: &IndexError) -> KeyError {
    match e {
        IndexError::Busy { .. } => KeyError::SessionsBusy,
        _ => KeyError::SessionsStore,
    }
}

/// Applies the configured limits to the stored sessions, at every start (ADR 0020 section 1):
/// afterwards the stored end alone decides, so a failure must disable the session routes, or a
/// session past a shortened limit would still be accepted. Blocking.
fn apply_limits(index: &mut Index, config: &Config, now: Timestamp) -> Result<(), KeyError> {
    let limits = configured_limits(config)?;
    let old = if config.session_limits_unset() {
        OldSessions::EndByOldDefaults
    } else {
        OldSessions::AsConfigured
    };
    let now = UnixMs::try_from(now)
        .inspect_err(|e| tracing::warn!(cause = %e, "ended sessions are not removed at this start"))
        .ok();
    let removed = index
        .apply_session_limits(now, &limits, old)
        .map_err(|e| limits_error(&e))?;
    tracing::info!(
        idle_secs = config.session_idle_secs(),
        absolute_secs = config.session_absolute_secs(),
        removed,
        "session limits (an absolute limit of 0 is none)"
    );
    Ok(())
}

/// What the session routes will be built from.
pub(super) enum Sessions {
    /// The cookie routes work.
    Ready(Box<Settings>),
    /// The key or the limits could not be loaded: the cookie routes answer `503`.
    Unavailable,
}

/// The start-up settings of the session routes.
pub(super) struct Settings {
    limits: SessionLimits,
    allowed_origins: Vec<AllowedOrigin>,
    secure_origin: bool,
    tls: bool,
    environment: Environment,
    csrf_key: ApiCsrfKey,
}

impl Settings {
    /// The API's configuration, with the bundle id of the UI that is actually served.
    pub(super) fn into_config(self, ui_bundle: Option<String>) -> SessionConfig {
        SessionConfig {
            limits: self.limits,
            allowed_origins: self.allowed_origins,
            secure_origin: self.secure_origin,
            tls: self.tls,
            environment: self.environment,
            ui_bundle,
            csrf_key: self.csrf_key,
        }
    }
}

/// The session settings for `config` and the listener bound at `listener` (`tls`: that listener
/// terminates TLS itself). Logs the one `error` line when the key could not be loaded.
pub(super) fn prepare(
    config: &Config,
    listener: SocketAddr,
    tls: bool,
    key: Result<CsrfKey, KeyError>,
) -> Sessions {
    let settings = key.and_then(|key| {
        let limits = configured_limits(config)?;
        Ok(Settings {
            limits,
            allowed_origins: allowed_origins(config, listener, tls),
            secure_origin: config.secure_origin(),
            tls,
            environment: config.environment(),
            csrf_key: ApiCsrfKey::from_bytes(key.as_bytes()),
        })
    });
    match settings {
        Ok(s) => Sessions::Ready(Box::new(s)),
        Err(e) => {
            log_disabled(e);
            Sessions::Unavailable
        }
    }
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

/// The allowed `Origin` set of ADR 0009 section 4.2: the origins the listener itself implies,
/// then every `api.allowed_origins` entry (duplicates dropped).
///
/// * A loopback listener implies the three loopback origins at its port, `https` when the
///   listener has TLS and `http` when it has not.
/// * A TLS listener on any other address implies `https://<address>:<port>` (the address
///   literal); a wildcard address implies nothing, so only configured origins can log in.
/// * A plain listener that is not loopback implies nothing (the config refuses to start one).
pub(super) fn allowed_origins(
    config: &Config,
    listener: SocketAddr,
    tls: bool,
) -> Vec<AllowedOrigin> {
    let port = listener.port();
    let scheme = if tls { "https" } else { "http" };
    let ip = listener.ip().to_canonical();
    let implied: Vec<String> = if is_loopback(ip) {
        ["127.0.0.1", "[::1]", "localhost"]
            .iter()
            .map(|host| format!("{scheme}://{host}:{port}"))
            .collect()
    } else if tls && !ip.is_unspecified() {
        let host = match ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        vec![format!("https://{host}:{port}")]
    } else {
        Vec::new()
    };
    let mut out: Vec<AllowedOrigin> = Vec::new();
    let derived = implied
        .iter()
        .filter_map(|text| AllowedOrigin::parse_header(text).ok());
    for origin in derived.chain(config.allowed_origins().iter().cloned()) {
        if !out.contains(&origin) {
            out.push(origin);
        }
    }
    out
}

#[cfg(test)]
mod tests;
