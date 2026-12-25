//! Planning a change of the operating mode (ADR 0014 section 5). Pure: it decides, it stores nothing.
//!
//! The CLI and the admin API both call [`plan_change`], so the refusals cannot differ.

use std::fmt;

use super::{Decision, EgressPurpose, Mode, decide};
use crate::config::bind::BindClass;

/// One "purpose (class)" pair of the egress inventory, for example `camera (Public)`.
///
/// The class is part of it because a purpose can lose one class only: below `full` a camera on
/// the LAN stays reachable and one on a public address does not (ADR 0014 rows E1 and E2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EgressPair {
    /// The purpose.
    pub purpose: EgressPurpose,
    /// The class of the peer.
    pub class: BindClass,
}

impl fmt::Display for EgressPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({:?})", self.purpose, self.class)
    }
}

/// The rows of the egress inventory (ADR 0014 section 2.2), in table order, with the classes of
/// each. It fixes only what is listed and in which order; [`decide`] says what a mode allows. A
/// test fails when `decide` allows a pair that is not here.
const ROWS: [(EgressPurpose, &[BindClass]); 15] = {
    use BindClass as C;
    use EgressPurpose as P;
    const LAN: &[BindClass] = &[C::Private, C::UniqueLocal];
    const HOST_LAN: &[BindClass] = &[C::Loopback, C::Private, C::UniqueLocal];
    const LOCAL: &[BindClass] = &[
        C::Loopback,
        C::Private,
        C::UniqueLocal,
        C::Cgnat,
        C::TailnetV6,
    ];
    const ANY: &[BindClass] = &[
        C::Loopback,
        C::Private,
        C::UniqueLocal,
        C::Cgnat,
        C::TailnetV6,
        C::Public,
    ];
    const PUBLIC: &[BindClass] = &[C::Public];
    [
        (P::Camera, LOCAL),                                           // E1
        (P::Camera, PUBLIC),                                          // E2
        (P::Discovery, LAN),                                          // E3
        (P::LocalProbe, LOCAL),                                       // E4
        (P::LocalProbe, PUBLIC),                                      // E4b
        (P::RestreamUpstream, HOST_LAN),                              // E5
        (P::IceServer, LOCAL),                                        // E6
        (P::IceServer, PUBLIC),                                       // E7
        (P::VendorCloud, PUBLIC),                                     // E8
        (P::Backup, ANY),                                             // E9
        (P::Notify, ANY),                                             // E10
        (P::UpdateCheck, PUBLIC),                                     // E11
        (P::RuntimeModelCloud, PUBLIC),                               // E12
        (P::RuntimeModelCloud, HOST_LAN),                             // E12b
        (P::DoctorUpnp, &[C::Private, C::UniqueLocal, C::LinkLocal]), // E16
    ]
};

/// The pairs that `from` allows and `to` denies, in the order of the inventory table. Empty when
/// `to` is not lower than `from`.
///
/// [`plan_change`] uses it for a requested change. The clamp to a lowered ceiling, which has no
/// request and no confirmation, uses it directly.
#[must_use]
pub fn newly_denied(from: Mode, to: Mode) -> Vec<EgressPair> {
    let allows = |mode, pair: EgressPair| decide(mode, pair.purpose, pair.class) == Decision::Allow;
    ROWS.iter()
        .flat_map(|&(purpose, classes)| {
            classes
                .iter()
                .map(move |&class| EgressPair { purpose, class })
        })
        .filter(|&pair| allows(from, pair) && !allows(to, pair))
        .collect()
}

/// An accepted change of the mode, not yet stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeChange {
    /// The mode before the change.
    pub from: Mode,
    /// The mode after it.
    pub to: Mode,
    /// What the change disables, in table order; empty for a raise.
    pub disabled: Vec<EgressPair>,
}

/// Why a requested change was refused. Nothing is written for any of them. No variant carries
/// the confirmation text (ERR-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ModeChangeError {
    /// The requested mode is above the ceiling of the config file.
    #[error("mode {needed} is above the ceiling: mode.max must be at least {needed}")]
    AboveCeiling {
        /// The lowest ceiling that admits the request, which is the requested mode.
        needed: Mode,
    },
    /// The requested mode is the current one.
    #[error("the requested mode is already the current mode")]
    NoChange,
    /// The confirmation is missing or is not exactly the name of the requested mode.
    #[error("the confirmation must be exactly the name of the requested mode")]
    ConfirmationMismatch,
}

/// Decides whether the mode may change from `current` to `requested`.
///
/// The checks run in this order, so every input has one outcome:
///
/// 1. `requested` above `ceiling` is [`AboveCeiling`](ModeChangeError::AboveCeiling), whatever
///    `current` is. When the ceiling was lowered below `current`, this also refuses a request
///    for `current` itself and a lowering that would still end above the ceiling: the mode never
///    ends above the ceiling, and the mode in force is no longer `current`. A lowering to the
///    ceiling or below is accepted.
/// 2. `requested` equal to `current` is [`NoChange`](ModeChangeError::NoChange).
/// 3. `confirmation` must equal the name of `requested` byte for byte (no trimming, no case
///    folding); an empty string is a missing confirmation.
///
/// # Errors
/// [`ModeChangeError`], one variant per check.
pub fn plan_change(
    current: Mode,
    requested: Mode,
    ceiling: Mode,
    confirmation: &str,
) -> Result<ModeChange, ModeChangeError> {
    if requested > ceiling {
        return Err(ModeChangeError::AboveCeiling { needed: requested });
    }
    if requested == current {
        return Err(ModeChangeError::NoChange);
    }
    if confirmation != requested.as_str() {
        return Err(ModeChangeError::ConfirmationMismatch);
    }
    Ok(ModeChange {
        from: current,
        to: requested,
        disabled: newly_denied(current, requested),
    })
}

#[cfg(test)]
mod tests;
