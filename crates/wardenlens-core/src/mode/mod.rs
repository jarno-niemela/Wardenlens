//! Operating mode and the pure egress policy (ADR 0014 sections 1, 2, 4.1 and 5). Pure: no I/O.
//!
//! - [`Mode`]: `privacy` < `agents` < `backup` < `full`; the derived `Ord` is the nesting.
//! - [`EgressPurpose`]: one variant per purpose of the ADR's egress inventory (rows E1 to E12 and
//!   E16). E13 (`dns`) is a step of another purpose's request and E14 and E15 are not sockets of
//!   Wardenlens, so they have no variant.
//! - [`decide`]: the pure policy over (mode, purpose, class of the vetted peer address). The class
//!   comes from the one classifier, [`crate::config::bind::classify`]; there is no second one.
//! - [`plan_change`]: the pure decision on a requested change of the mode; [`ModeStore`] is the port
//!   that stores the mode with its audit, and [`effective_or_default`] the only source of a default.
//! - [`Connector`]: the port the one adapter crate implements; every outbound socket goes through it.
//!
//! What the pure policy does not do: resolve names, check the metadata deny set of ADR 0014 4.2
//! step 2a (it needs the address, `decide` sees only a class), register leases or log. Those belong
//! to the adapter (`wardenlens-egress`).

use std::fmt;
use std::str::FromStr;

use crate::config::bind::BindClass;

mod change;
mod connector;
mod store;

pub use change::{EgressPair, ModeChange, ModeChangeError, newly_denied, plan_change};
pub use connector::{ApprovedAddr, Connector, EgressError, EgressRequest};
#[cfg(any(test, feature = "test-support"))]
pub use store::MemoryModeStore;
pub use store::{
    Actor, MODE_HISTORY_MAX, ModeChangeRecord, ModeStore, ModeStoreError, effective_or_default,
};

/// The operating mode. The declaration order is the nesting: a mode allows what every lower mode allows.
///
/// There is no `Default`: the only default is the one [`effective_or_default`] (ADR 0014 section 5)
/// supplies, so there is no second, divergent default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mode {
    /// Cameras on local classes, no cloud service.
    Privacy,
    /// `privacy` plus cloud development and operations agents and opted-in cloud model calls.
    Agents,
    /// `agents` plus backups.
    Backup,
    /// `backup` plus everything else that leaves the host.
    Full,
}

impl Mode {
    /// Every mode, lowest first.
    pub const ALL: [Self; 4] = [Self::Privacy, Self::Agents, Self::Backup, Self::Full];

    /// The lowercase name; [`FromStr`] accepts exactly these four strings.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Privacy => "privacy",
            Self::Agents => "agents",
            Self::Backup => "backup",
            Self::Full => "full",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not one of the four mode names. The message never echoes the input (SEC-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ModeError {
    /// Not exactly `privacy`, `agents`, `backup` or `full` (case, whitespace and look-alikes are refused).
    #[error("operating mode must be exactly one of: privacy, agents, backup, full")]
    Unknown,
}

impl FromStr for Mode {
    type Err = ModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|m| m.as_str() == s)
            .ok_or(ModeError::Unknown)
    }
}

/// Why an outbound connection is requested: one variant per purpose of the ADR 0014 inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EgressPurpose {
    /// E1, E2: a camera (RTSP, ONVIF, Baichuan, Dahua, Tapo local, vendor-local).
    Camera,
    /// E3: WS-Discovery; peers are LAN only. Datagram-only: the adapter's obligation is that no TCP
    /// connect or lease is made with this purpose, and that a send goes only to
    /// `239.255.255.250:3702` (ADR 0014 4.6). `decide` judges the class of a reply source.
    Discovery,
    /// E4, E4b: `wardenlens health` to the configured `api.listen`.
    LocalProbe,
    /// E5: staging reads production's live endpoint; loopback and LAN only.
    RestreamUpstream,
    /// E6, E7: a STUN or TURN server.
    IceServer,
    /// E8: a camera vendor's cloud service.
    VendorCloud,
    /// E9: a backup target.
    Backup,
    /// E10: push or notification delivery.
    Notify,
    /// E11: a version check.
    UpdateCheck,
    /// E12, E12b: the running service calls a model API the owner opted into.
    RuntimeModelCloud,
    /// E16: `wardenlens doctor` detects `UPnP` port mappings; peers are the default route's next hops.
    /// Datagram-only except TCP to the next-hop set: the adapter's obligation is to refuse any other
    /// TCP connect or lease with this purpose, whatever `decide` says about the class (ADR 0014 4.6).
    DoctorUpnp,
}

impl EgressPurpose {
    /// Every purpose, in inventory order.
    pub const ALL: [Self; 11] = [
        Self::Camera,
        Self::Discovery,
        Self::LocalProbe,
        Self::RestreamUpstream,
        Self::IceServer,
        Self::VendorCloud,
        Self::Backup,
        Self::Notify,
        Self::UpdateCheck,
        Self::RuntimeModelCloud,
        Self::DoctorUpnp,
    ];

    /// The id used in the ADR and in logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Discovery => "discovery",
            Self::LocalProbe => "local_probe",
            Self::RestreamUpstream => "restream_upstream",
            Self::IceServer => "ice_server",
            Self::VendorCloud => "vendor_cloud",
            Self::Backup => "backup",
            Self::Notify => "notify",
            Self::UpdateCheck => "update_check",
            Self::RuntimeModelCloud => "runtime_model_cloud",
            Self::DoctorUpnp => "doctor_upnp",
        }
    }

    /// The lowest mode in which any row of this purpose allows a connection (ADR 0014 4.2 step 1:
    /// below it the request is refused before DNS). A class-specific row may need a higher mode;
    /// see [`decide`].
    #[must_use]
    pub const fn min_mode(self) -> Mode {
        match self {
            Self::Camera
            | Self::Discovery
            | Self::LocalProbe
            | Self::RestreamUpstream
            | Self::IceServer
            | Self::DoctorUpnp => Mode::Privacy,
            Self::RuntimeModelCloud => Mode::Agents,
            Self::Backup => Mode::Backup,
            Self::VendorCloud | Self::Notify | Self::UpdateCheck => Mode::Full,
        }
    }

    /// The mode of the inventory row that lists `class` for this purpose, or `None` when no row
    /// does (the class is then denied in every mode). A pass-list with no wildcard arm: adding a
    /// [`BindClass`] does not compile until every purpose names it.
    const fn row_mode(self, class: BindClass) -> Option<Mode> {
        use BindClass as C;
        match self {
            // E1, E2.
            Self::Camera | Self::IceServer | Self::LocalProbe => match class {
                C::Loopback | C::Private | C::UniqueLocal | C::Cgnat | C::TailnetV6 => {
                    Some(Mode::Privacy)
                }
                C::Public => Some(Mode::Full),
                C::LinkLocal | C::Unspecified | C::Refused => None,
            },
            // E3: replies from the LAN only.
            Self::Discovery => match class {
                C::Private | C::UniqueLocal => Some(Mode::Privacy),
                C::Loopback
                | C::TailnetV6
                | C::LinkLocal
                | C::Cgnat
                | C::Unspecified
                | C::Public
                | C::Refused => None,
            },
            // E5.
            Self::RestreamUpstream => match class {
                C::Loopback | C::Private | C::UniqueLocal => Some(Mode::Privacy),
                C::TailnetV6
                | C::LinkLocal
                | C::Cgnat
                | C::Unspecified
                | C::Public
                | C::Refused => None,
            },
            // E8, E11.
            Self::VendorCloud | Self::UpdateCheck => match class {
                C::Public => Some(Mode::Full),
                C::Loopback
                | C::Private
                | C::UniqueLocal
                | C::TailnetV6
                | C::LinkLocal
                | C::Cgnat
                | C::Unspecified
                | C::Refused => None,
            },
            // E9, E10: the row's own mode for every class it lists.
            Self::Backup | Self::Notify => match class {
                C::Loopback | C::Private | C::UniqueLocal | C::Cgnat | C::TailnetV6 | C::Public => {
                    Some(self.min_mode())
                }
                C::LinkLocal | C::Unspecified | C::Refused => None,
            },
            // E12, E12b: a public API or a LAN model server; a tailnet one is in no row.
            Self::RuntimeModelCloud => match class {
                C::Loopback | C::Private | C::UniqueLocal | C::Public => Some(Mode::Agents),
                C::TailnetV6 | C::LinkLocal | C::Cgnat | C::Unspecified | C::Refused => None,
            },
            // E16: the default route's next hops, LAN or link-local.
            Self::DoctorUpnp => match class {
                C::Private | C::UniqueLocal | C::LinkLocal => Some(Mode::Privacy),
                C::Loopback | C::TailnetV6 | C::Cgnat | C::Unspecified | C::Public | C::Refused => {
                    None
                }
            },
        }
    }

    /// Step 1 of ADR 0014 4.2: refuses, before any resolver call or socket, when the purpose has
    /// no row at all in `mode`.
    ///
    /// # Errors
    /// [`EgressError::Denied`] naming the mode, the purpose and the mode that is needed.
    pub fn check_mode(self, mode: Mode) -> Result<(), EgressError> {
        let needed = self.min_mode();
        if mode >= needed {
            Ok(())
        } else {
            Err(EgressError::Denied {
                mode,
                purpose: self,
                needed,
            })
        }
    }
}

impl fmt::Display for EgressPurpose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The verdict of [`decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// A row of the inventory allows this purpose to this class in this mode.
    Allow,
    /// A row lists the class but needs a higher mode (log reason `deny_mode`, ADR 0014 4.3).
    DenyMode {
        /// The lowest mode in which that row allows the connection.
        needed: Mode,
    },
    /// No row of the purpose lists the class: denied in every mode (log reason `deny_class`).
    DenyClass {
        /// The class of the refused address.
        class: BindClass,
    },
}

/// The pure egress policy: whether `purpose` may reach a peer of class `peer` in `mode`.
///
/// The caller classifies the vetted address with [`crate::config::bind::classify`] (an IPv4-mapped
/// IPv6 address by its IPv4 form) and applies the metadata deny set first.
///
/// The adapter's obligation: `Allow` is a verdict on the class of a peer, not a licence to open
/// any socket. `Discovery` and `DoctorUpnp` are datagram-only purposes (`DoctorUpnp` may also use
/// TCP to the default route's next-hop set, ADR 0014 4.6); an `Allow` for them does not permit an
/// arbitrary TCP connect.
#[must_use]
pub fn decide(mode: Mode, purpose: EgressPurpose, peer: BindClass) -> Decision {
    match purpose.row_mode(peer) {
        None => Decision::DenyClass { class: peer },
        Some(needed) if mode >= needed => Decision::Allow,
        Some(needed) => Decision::DenyMode { needed },
    }
}

impl Decision {
    /// `Ok` for [`Decision::Allow`], else the matching [`EgressError`] (one mapping for every connector).
    ///
    /// # Errors
    /// [`EgressError::Denied`] or [`EgressError::DeniedAddress`].
    pub fn into_result(self, mode: Mode, purpose: EgressPurpose) -> Result<(), EgressError> {
        match self {
            Self::Allow => Ok(()),
            Self::DenyMode { needed } => Err(EgressError::Denied {
                mode,
                purpose,
                needed,
            }),
            Self::DenyClass { class } => Err(EgressError::DeniedAddress {
                mode,
                purpose,
                class,
            }),
        }
    }
}

#[cfg(test)]
mod tests;
