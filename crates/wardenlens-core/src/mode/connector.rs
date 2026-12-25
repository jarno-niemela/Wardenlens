//! The request, error, lease and port types of the connector (ADR 0014 section 4.1).

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;

use super::{EgressPurpose, Mode};
use crate::camera::Host;
use crate::config::bind::{BindClass, classify};

/// One outbound connection request. `Debug` prints the host redacted (it is a [`Host`]) and omits
/// the port (SEC-6; ADR 0014 4.3: a log never carries a host, an address or a port).
#[derive(Clone, PartialEq, Eq)]
pub struct EgressRequest {
    /// Why the connection is made; the caller chooses it and code review checks it (ADR 0014 2.2).
    pub purpose: EgressPurpose,
    /// A name or an IP literal.
    pub host: Host,
    /// The destination port.
    pub port: u16,
}

impl fmt::Debug for EgressRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EgressRequest")
            .field("purpose", &self.purpose)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

/// Why a request was refused or failed. No variant carries a host, an address or a port (SEC-6);
/// each names the mode and the purpose.
///
/// Mapping to the `decision` field of the `egress` event (ADR 0014 4.3): [`Denied`](Self::Denied)
/// is `deny_mode`; [`DeniedAddress`](Self::DeniedAddress), [`DeniedMetadata`](Self::DeniedMetadata)
/// and [`DatagramOnly`](Self::DatagramOnly) are `deny_class`; [`TooManyAnswers`](Self::TooManyAnswers),
/// [`NoAnswers`](Self::NoAnswers), [`ResolveFailed`](Self::ResolveFailed) and
/// [`ResolveTimedOut`](Self::ResolveTimedOut) are `deny_answers`; [`Unreachable`](Self::Unreachable)
/// follows an `allow`. A log field is built from this mapping, never from a `Debug` name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EgressError {
    /// The purpose needs a higher mode.
    #[error("egress for purpose {purpose} is denied in mode {mode}: it needs mode {needed}")]
    Denied {
        /// The mode in force.
        mode: Mode,
        /// The refused purpose.
        purpose: EgressPurpose,
        /// The lowest mode in which a row allows it.
        needed: Mode,
    },
    /// No row of the purpose allows the class of the address, in any mode.
    #[error(
        "egress for purpose {purpose} in mode {mode} is denied: no row allows an address of class {class:?}"
    )]
    DeniedAddress {
        /// The mode in force.
        mode: Mode,
        /// The refused purpose.
        purpose: EgressPurpose,
        /// The class of the first refused answer.
        class: BindClass,
    },
    /// The host is, or resolved to, a cloud metadata address: refused for every purpose in every
    /// mode (ADR 0014 4.2 step 2a).
    #[error(
        "egress for purpose {purpose} in mode {mode} is denied: the host is a cloud metadata address"
    )]
    DeniedMetadata {
        /// The mode in force.
        mode: Mode,
        /// The refused purpose.
        purpose: EgressPurpose,
    },
    /// The purpose sends datagrams only, so it gets no connection and no lease (ADR 0014 4.6).
    #[error(
        "egress for purpose {purpose} in mode {mode} is denied: the purpose is for datagrams only"
    )]
    DatagramOnly {
        /// The mode in force.
        mode: Mode,
        /// The refused purpose.
        purpose: EgressPurpose,
    },
    /// The name resolved to more addresses than the connector accepts (ADR 0014 4.2 step 2).
    #[error(
        "egress for purpose {purpose} in mode {mode} is denied: the name resolved to too many addresses"
    )]
    TooManyAnswers {
        /// The mode in force.
        mode: Mode,
        /// The refused purpose.
        purpose: EgressPurpose,
    },
    /// The name resolved to no address.
    #[error("egress for purpose {purpose} in mode {mode} failed: the name resolved to no address")]
    NoAnswers {
        /// The mode in force.
        mode: Mode,
        /// The purpose of the failed request.
        purpose: EgressPurpose,
    },
    /// The resolver reported an error, an unknown name included.
    #[error("egress for purpose {purpose} in mode {mode} failed: the name could not be resolved")]
    ResolveFailed {
        /// The mode in force.
        mode: Mode,
        /// The purpose of the failed request.
        purpose: EgressPurpose,
    },
    /// The resolver did not answer in time.
    #[error("egress for purpose {purpose} in mode {mode} failed: resolving the name timed out")]
    ResolveTimedOut {
        /// The mode in force.
        mode: Mode,
        /// The purpose of the failed request.
        purpose: EgressPurpose,
    },
    /// The request was allowed but no connection was made: every vetted address refused it, or the
    /// time for the request ran out.
    #[error("egress for purpose {purpose} in mode {mode} was allowed but the connection failed")]
    Unreachable {
        /// The mode in force.
        mode: Mode,
        /// The purpose of the failed connection.
        purpose: EgressPurpose,
    },
}

impl EgressError {
    /// Whether Wardenlens refused the request, as opposed to a request it allowed that failed.
    /// A caller must not retry a denial at once or with a backoff, as it does a failure. It may ask
    /// again after a long wait (`serve` does so every 15 minutes), because one wrong answer of a
    /// resolver is enough for a denial. The match has no wildcard, so a new variant does not
    /// compile until someone decides which of the two it is.
    #[must_use]
    pub const fn is_denial(&self) -> bool {
        match self {
            Self::Denied { .. }
            | Self::DeniedAddress { .. }
            | Self::DeniedMetadata { .. }
            | Self::DatagramOnly { .. }
            | Self::TooManyAnswers { .. } => true,
            // A DNS outage passes: it must not end a camera's source for good.
            Self::NoAnswers { .. }
            | Self::ResolveFailed { .. }
            | Self::ResolveTimedOut { .. }
            | Self::Unreachable { .. } => false,
        }
    }
}

/// A vetted address a library may dial itself (a lease, ADR 0014 4.1). `Debug` omits the address.
///
/// The revocation handle of ADR 0014 4.4 belongs to the adapter crate, which wraps this value.
///
/// Not `Clone`: a lease is handed to one holder (nothing needs a copy; the adapter wraps it).
/// Core cannot restrict a constructor to one crate, so [`ApprovedAddr::new`] is on the
/// `disallowed-methods` list of ADR 0014 4.7, allowed only in `crates/wardenlens-egress/src`.
#[derive(PartialEq, Eq)]
pub struct ApprovedAddr {
    addr: SocketAddr,
    purpose: EgressPurpose,
    class: BindClass,
}

impl ApprovedAddr {
    /// For connector implementations only (ADR 0014 4.7 lists it): `addr` must be an address
    /// `decide` allowed for `purpose`. The class is derived here from the canonical form of
    /// `addr` (an IPv4-mapped address by its IPv4 form), so a lease cannot misstate it.
    #[must_use]
    pub fn new(addr: SocketAddr, purpose: EgressPurpose) -> Self {
        let class = classify(addr.ip().to_canonical());
        Self {
            addr,
            purpose,
            class,
        }
    }

    /// The vetted address. Sensitive: call at the last moment.
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The purpose of the row that admitted it.
    #[must_use]
    pub const fn purpose(&self) -> EgressPurpose {
        self.purpose
    }

    /// The class of the row that admitted it.
    #[must_use]
    pub const fn class(&self) -> BindClass {
        self.class
    }
}

impl fmt::Debug for ApprovedAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovedAddr")
            .field("purpose", &self.purpose)
            .field("class", &self.class)
            .finish_non_exhaustive()
    }
}

/// The port every outbound connection passes (ADR 0014 4; ADR 0004 section 1: generics, never `dyn`).
/// The adapter crate `wardenlens-egress` implements it; no other code creates an outbound socket.
pub trait Connector {
    /// The connected stream.
    type Stream: Send;

    /// Decides, resolves, vets and connects. A denied request opens no socket.
    ///
    /// `Allow` from [`decide`](super::decide) does not license an arbitrary TCP connect:
    /// `discovery` and `doctor_upnp` are datagram-only purposes (the adapter refuses them here),
    /// except `doctor_upnp` TCP to the default route's next-hop set (ADR 0014 4.6).
    ///
    /// # Errors
    /// [`EgressError`]: denied by the mode or the address class, or the connection failed.
    fn connect(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<Self::Stream, EgressError>> + Send;

    /// Decides, resolves and vets, but does not connect: for a library that dials itself.
    ///
    /// # Errors
    /// [`EgressError`]: denied by the mode or the address class.
    fn approve(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<ApprovedAddr, EgressError>> + Send;
}
