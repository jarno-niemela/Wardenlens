//! The verdict on an event (ADR 0017 section 6): whether it is a false alarm, why, and which
//! changes of that opinion are allowed.

use super::EventKind;

/// The one kind that is judged.
pub(super) const JUDGED_KIND: EventKind = EventKind::Motion;

/// Why an event was filtered (ADR 0017 sections 5 and 6; stored codes are append-only).
///
/// A new reason needs a new migration of the index that at least raises its schema version, so that
/// an older build refuses the file as too new instead of reporting a corrupt row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FilterReason {
    /// Code 1: only the usual motion of a learned or added area.
    UsualMotion,
    /// Code 2: a streak in infrared, such as an insect or rain close to the lens.
    Streak,
    /// Code 3: the light changed and nothing moved.
    LightChange,
    /// Code 5: only motion where the user does not watch. (ADR 0017 section 6 keeps 4 for an event
    /// that a user marked.)
    NotWatched,
}

impl FilterReason {
    /// Every reason, in code order.
    pub const ALL: [Self; 4] = [
        Self::UsualMotion,
        Self::Streak,
        Self::LightChange,
        Self::NotWatched,
    ];

    /// The stored code: 1 to 3 or 5.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::UsualMotion => 1,
            Self::Streak => 2,
            Self::LightChange => 3,
            Self::NotWatched => 5,
        }
    }

    /// The reason stored under `code`; `None` for every other number.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::UsualMotion),
            2 => Some(Self::Streak),
            3 => Some(Self::LightChange),
            5 => Some(Self::NotWatched),
            _ => None,
        }
    }

    /// The lowercase name used in the REST and WebSocket JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UsualMotion => "usual_motion",
            Self::Streak => "streak",
            Self::LightChange => "light_change",
            Self::NotWatched => "not_watched",
        }
    }
}

/// How many closed `motion` events of a camera got which verdict (ADR 0017 section 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VerdictCounts {
    /// A rule or a user said real.
    pub real: u64,
    /// Shown without a judgement: no analysis, no evidence in time, or doubt.
    pub none: u64,
    /// By [`FilterReason`], in the order of [`FilterReason::ALL`].
    pub filtered: [u64; FilterReason::ALL.len()],
}

/// What the video analysis, or a user, thinks of an event (ADR 0017 section 6; stored codes are
/// append-only). Everything but `Filtered` is shown: a failure or a doubt ends in `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// Code 0: no judgement (another kind, no analysis, no evidence in time, or doubt).
    None,
    /// Code 1: being judged.
    Pending,
    /// Code 2: a rule said real, or a user did. Final.
    Real,
    /// Code 3: a false alarm, always with its reason.
    Filtered(FilterReason),
}

impl Verdict {
    /// Whether an event of `kind` can carry a verdict other than `None`: only `motion` is judged.
    #[must_use]
    pub const fn applies_to(kind: EventKind) -> bool {
        matches!(kind, JUDGED_KIND)
    }

    /// Whether an event with this verdict, open or closed, may be changed to `to`: the only place
    /// that decides it (SEC-10), for the judge, the engine's timers, a stop and a user alike.
    ///
    /// `Pending` may become anything, `None` only `Real`, `Filtered` only `Real` or `None`, and
    /// `Real` nothing. The same verdict again is no change, so it is `false` too. Of the reasons only
    /// `NotWatched` may become another one, `UsualMotion`: it says that nothing moved anywhere else.
    ///
    /// One exception, which needs more than the two verdicts: the engine also refuses a late `Filtered`
    /// for a closed event unless the newest valid frame was at most 2 s old at the close.
    ///
    /// Whether a lost analysis changes the verdict is not decided here: complete evidence can keep a
    /// `Filtered` (ADR 0019 section 4).
    #[must_use]
    pub const fn may_become(self, to: Self) -> bool {
        match (self, to) {
            (Self::Pending, Self::None | Self::Real | Self::Filtered(_))
            | (Self::None, Self::Real)
            | (Self::Filtered(_), Self::Real | Self::None)
            | (
                Self::Filtered(FilterReason::NotWatched),
                Self::Filtered(FilterReason::UsualMotion),
            ) => true,
            (Self::Real | Self::None | Self::Filtered(_), _) | (Self::Pending, Self::Pending) => {
                false
            }
        }
    }

    /// Whether a closed event with this verdict can have a recap (ADR 0017 section 7): not a false alarm, nor one that is
    /// still being judged.
    #[must_use]
    pub const fn recap_eligible(self) -> bool {
        match self {
            Self::None | Self::Real => true,
            Self::Pending | Self::Filtered(_) => false,
        }
    }

    /// The stored code of the verdict, 0 to 3.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Pending => 1,
            Self::Real => 2,
            Self::Filtered(_) => 3,
        }
    }

    /// Why the event was filtered; `None` for every other verdict.
    #[must_use]
    pub const fn filter_reason(self) -> Option<FilterReason> {
        match self {
            Self::Filtered(reason) => Some(reason),
            Self::None | Self::Pending | Self::Real => None,
        }
    }

    /// The verdict stored as `code` and `reason`; `None` for an unknown code, and unless a reason
    /// is given exactly for code 3.
    #[must_use]
    pub const fn from_codes(code: u8, reason: Option<u8>) -> Option<Self> {
        match (code, reason) {
            (0, None) => Some(Self::None),
            (1, None) => Some(Self::Pending),
            (2, None) => Some(Self::Real),
            (3, Some(reason)) => match FilterReason::from_code(reason) {
                Some(reason) => Some(Self::Filtered(reason)),
                None => None,
            },
            _ => None,
        }
    }

    /// The lowercase name used in the REST and WebSocket JSON, without the reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pending => "pending",
            Self::Real => "real",
            Self::Filtered(_) => "filtered",
        }
    }
}
