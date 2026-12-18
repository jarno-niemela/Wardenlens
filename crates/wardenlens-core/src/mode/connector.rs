//! The request, error, lease and port types of the connector (ADR 0014 section 4.1).

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;

use super::{EgressPurpose, Mode};
use crate::camera::Host;
use crate::config::bind::BindClass;

/// One outbound connection request. `Debug` prints the host redacted (it is a [`Host`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressRequest {
    /// Why the connection is made; the caller chooses it and code review checks it (ADR 0014 2.2).
    pub purpose: EgressPurpose,
    /// A name or an IP literal.
    pub host: Host,
    /// The destination port.
    pub port: u16,
}

/// Why a request was refused or failed. No variant carries a host, an address or a port (SEC-6);
/// each names the mode and the purpose.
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
    /// The request was allowed but the connection could not be made.
    #[error("egress for purpose {purpose} in mode {mode} was allowed but the connection failed")]
    Unreachable {
        /// The mode in force.
        mode: Mode,
        /// The purpose of the failed connection.
        purpose: EgressPurpose,
    },
}

/// A vetted address a library may dial itself (a lease, ADR 0014 4.1). `Debug` omits the address.
///
/// The revocation handle of ADR 0014 4.4 belongs to the adapter crate, which wraps this value.
#[derive(Clone, PartialEq, Eq)]
pub struct ApprovedAddr {
    addr: SocketAddr,
    purpose: EgressPurpose,
    class: BindClass,
}

impl ApprovedAddr {
    /// For connector implementations: `addr` must be an address `decide` allowed for `purpose` at `class`.
    #[must_use]
    pub const fn new(addr: SocketAddr, purpose: EgressPurpose, class: BindClass) -> Self {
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
