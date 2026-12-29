//! Config errors. A message names the key (a `'static` string of this crate) and the reason. It
//! never contains the rejected value, an unknown key name or any other input text, and toml's own
//! messages are never forwarded because they quote the input (SEC-6).

use super::bind::BindError;
use crate::live::NetParseError;
use crate::mode::Mode;

/// Why a listen address was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ListenProblem {
    /// Not an `ip:port` socket address (a hostname, a missing port, a named scope id, ...).
    NotSocketAddr,
    /// A well-formed address the LAN-only rule refuses.
    Bind(BindError),
}

/// Why a path was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PathProblem {
    /// Does not start with `/`.
    NotAbsolute,
    /// Empty or longer than 4096 bytes.
    BadLength,
    /// Contains a control character (including NUL) or an invisible one (a Unicode format
    /// character such as a bidi override, a line or paragraph separator, a zero-width character).
    ControlChar,
    /// Contains a `.` or `..` component.
    DotComponent,
    /// Contains an empty component (`//`) or ends in `/`.
    NotCanonical,
    /// Is `/` itself.
    Root,
}

/// Which relation between two paths was violated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConflictKind {
    /// The two paths are equal.
    Same,
    /// The first path lies inside the second (or the other way round for the two roots).
    Nested,
}

/// Why an `api.allowed_origins` entry was rejected. None of them echoes the entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OriginProblem {
    /// Longer than 255 bytes.
    TooLong,
    /// Has no `scheme://` part.
    NoScheme,
    /// The scheme is neither `https` nor `http`.
    BadScheme,
    /// Contains userinfo (`@`).
    Userinfo,
    /// Contains a path (including a trailing slash), a query, a fragment or a backslash.
    PathQueryOrFragment,
    /// Contains a wildcard (`*`).
    Wildcard,
    /// The host is not ASCII (write an internationalised name in its `xn--` form).
    NonAsciiHost,
    /// The host is empty, has an empty or over-long label, a character outside letters, digits and
    /// `-`, or is a malformed IPv6 literal.
    BadHost,
    /// The port is empty, not a decimal number, zero or above 65535.
    BadPort,
    /// Scheme `http` for a host other than `localhost`, `127.0.0.1` and `[::1]`.
    HttpNotLoopback,
    /// The same origin as an earlier entry after normalisation.
    Duplicate,
}

/// Why a config was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The input exceeds the size cap.
    #[error("config is {len} bytes, more than the {max} byte limit")]
    TooLarge {
        /// Size of the input in bytes.
        len: usize,
        /// Maximum accepted size in bytes.
        max: usize,
    },
    /// Not valid TOML. Only the line is reported.
    #[error("config is not valid toml (line {})", line.map_or_else(|| "unknown".to_owned(), |l| l.to_string()))]
    Syntax {
        /// 1-based line, when known.
        line: Option<usize>,
    },
    /// A key this version does not know. The name is not echoed; the section is.
    #[error("unknown key in section [{section}]")]
    UnknownKey {
        /// The section holding it, `<root>` for the top level.
        section: &'static str,
    },
    /// A required key is absent.
    #[error("missing required key {key}")]
    Missing {
        /// Dotted key.
        key: &'static str,
    },
    /// The value has the wrong toml type.
    #[error("key {key} has the wrong type")]
    WrongType {
        /// Dotted key.
        key: &'static str,
    },
    /// An integer outside its range.
    #[error("key {key} is outside the range {min} to {max}")]
    OutOfRange {
        /// Dotted key.
        key: &'static str,
        /// Smallest accepted value.
        min: i64,
        /// Largest accepted value.
        max: i64,
    },
    /// An integer that is neither 0, which switches the limit off, nor inside the range.
    #[error("key {key} must be 0 (no limit) or in the range {min} to {max}")]
    NotZeroOrInRange {
        /// Dotted key.
        key: &'static str,
        /// Smallest accepted value other than 0.
        min: i64,
        /// Largest accepted value.
        max: i64,
    },
    /// `api.listen` is not acceptable.
    #[error("key api.listen rejected: {}", match reason {
        ListenProblem::NotSocketAddr => "not an ip:port socket address",
        ListenProblem::Bind(BindError::NotLan) => "not a loopback, private or link-local address",
        ListenProblem::Bind(BindError::UnspecifiedNotAllowed) => "unspecified address needs api.allow_unspecified_bind",
        ListenProblem::Bind(BindError::CgnatNotAllowed) => "100.64.0.0/10 needs api.allow_cgnat_bind",
        ListenProblem::Bind(BindError::PortZero) => "port 0 is not allowed",
    })]
    Listen {
        /// The reason.
        reason: ListenProblem,
    },
    /// A path key is not acceptable.
    #[error("key {key} rejected: {}", match reason {
        PathProblem::NotAbsolute => "path is not absolute",
        PathProblem::BadLength => "path is empty or too long",
        PathProblem::ControlChar => "path contains a control or invisible character",
        PathProblem::DotComponent => "path contains a . or .. component",
        PathProblem::NotCanonical => "path has an empty component or a trailing slash",
        PathProblem::Root => "path is the filesystem root",
    })]
    Path {
        /// Dotted key.
        key: &'static str,
        /// The reason.
        reason: PathProblem,
    },
    /// Two path keys collide.
    #[error("keys {key} and {other} {}", match reason {
        ConflictKind::Same => "must differ",
        ConflictKind::Nested => "must not lie inside one another",
    })]
    Conflict {
        /// Dotted key.
        key: &'static str,
        /// The other dotted key.
        other: &'static str,
        /// The reason.
        reason: ConflictKind,
    },
    /// A network list entry is not a valid `addr/prefix`.
    #[error("key {key} entry {entry} is not a valid network: {}", match reason {
        NetParseError::NoPrefix => "no /prefix length",
        NetParseError::BadAddress => "not an ip address",
        NetParseError::BadPrefix => "prefix length is not a number",
        NetParseError::PrefixTooLong => "prefix length is longer than the address",
    })]
    Network {
        /// Dotted key.
        key: &'static str,
        /// 1-based position in the list.
        entry: usize,
        /// The reason.
        reason: NetParseError,
    },
    /// A list has more entries than accepted.
    #[error("key {key} has more than {max} entries")]
    TooMany {
        /// Dotted key.
        key: &'static str,
        /// Largest accepted number of entries.
        max: usize,
    },
    /// An `api.allowed_origins` entry is not acceptable.
    #[error("key api.allowed_origins entry {entry} rejected: {}", match reason {
        OriginProblem::TooLong => "longer than 255 bytes",
        OriginProblem::NoScheme => "not of the form scheme://host[:port]",
        OriginProblem::BadScheme => "scheme is neither https nor http",
        OriginProblem::Userinfo => "contains userinfo",
        OriginProblem::PathQueryOrFragment => "contains a path, query, fragment or trailing slash",
        OriginProblem::Wildcard => "contains a wildcard",
        OriginProblem::NonAsciiHost => "host is not ascii, write it in its xn-- form",
        OriginProblem::BadHost => "host is not a valid name or ipv6 literal",
        OriginProblem::BadPort => "port is not a number from 1 to 65535",
        OriginProblem::HttpNotLoopback => "http is allowed only for localhost, 127.0.0.1 and [::1]",
        OriginProblem::Duplicate => "same origin as an earlier entry",
    })]
    Origin {
        /// 1-based position in the list.
        entry: usize,
        /// The reason.
        reason: OriginProblem,
    },
    /// `service.environment` is neither `production` nor `staging`.
    #[error("key service.environment must be \"production\" or \"staging\"")]
    UnknownEnvironment,
    /// Exactly one of the two TLS files is set.
    #[error("key {set} is set but {missing} is not; set both TLS files or neither")]
    TlsFilesUnpaired {
        /// The key that is set.
        set: &'static str,
        /// The key that is absent.
        missing: &'static str,
    },
    /// A listener that is not loopback has no TLS files.
    #[error("api.listen is not loopback and api.tls_cert_file / api.tls_key_file are not both set")]
    TlsRequired,
    /// A TLS listener on a wildcard address has no allowed origin, so no login could succeed.
    #[error(
        "api.listen is a wildcard address and api.allowed_origins is empty, so no origin can be derived"
    )]
    WildcardNeedsOrigins,
    /// `auth.session_idle_secs` exceeds `auth.session_absolute_secs`.
    #[error("key auth.session_idle_secs must not exceed auth.session_absolute_secs")]
    SessionIdleAboveAbsolute,
    /// `api.event_ws_per_principal` exceeds `api.event_ws_max_connections`: it could never be
    /// reached (ADR 0007 section 9).
    #[error("key api.event_ws_per_principal must not exceed api.event_ws_max_connections")]
    EventWsPerPrincipalAboveMax,
    /// A per-principal limit is above its total, so it could never be reached.
    #[error("key {key} must not exceed {total_key}")]
    AboveTotal {
        /// The per-principal key.
        key: &'static str,
        /// The total it is checked against.
        total_key: &'static str,
    },
    /// The live streams, event sockets, clips and downloads together exceed the connection
    /// budget (ADR 0008 section 7).
    #[error(
        "live.max_streams, api.event_ws_max_connections, clip.max_concurrent and api.max_downloads sum to more than {max}"
    )]
    CapSumTooLarge {
        /// The largest legal sum.
        max: u32,
    },
    /// `mode.max` is not one of the four mode names. The value is not echoed (SEC-6).
    #[error("key {key} must be exactly one of: privacy, agents, backup, full")]
    UnknownMode {
        /// Dotted key.
        key: &'static str,
    },
    /// A key is set to a non-off value that needs a higher mode than the effective one (ADR 0014
    /// section 6). Names the key and the modes only; the value could be a host.
    #[error("{key} needs mode {needed} (current: {current})")]
    NeedsMode {
        /// Dotted key.
        key: &'static str,
        /// The lowest mode that allows the key.
        needed: Mode,
        /// The effective mode it was checked against.
        current: Mode,
    },
    /// The live, clip or transfer limits are refused for a cause this loader does not name.
    #[error("the live, clip and transfer limits are refused")]
    LimitsRefused,
}
