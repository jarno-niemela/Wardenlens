//! What can be found in the frames of an event, and what each finding means.

use crate::events::{FilterReason, Verdict};

/// What the judge found, and so why it gave its verdict. For the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Finding {
    /// R1: something moved outside the mask in at least 3 frames.
    MovedOutside,
    /// R2: something inside the mask was much larger than usual there.
    MuchLarger,
    /// Doubt: a frame is missing or came in a warm-up, in the 3 s before the
    /// event or later.
    MissingFrames,
    /// Doubt, only for an event of the analysis: the light or the mode changed again
    /// while the picture settled. Such a series can raise an event, and so can
    /// somebody at the lens.
    LightSeries,
    /// Doubt, only for an event of the analysis: the method that raises events saw
    /// something move outside the mask, and the judge did not; or the two together saw
    /// something come from cells that are not watched into the mask.
    OnlyDetector,
    /// Doubt: the light or the mode of the camera changed.
    LightChange,
    /// Doubt: more than 15 % of the picture changed at once.
    WideChange,
    /// Doubt: something was seen outside the mask, too little for
    /// [`MovedOutside`](Self::MovedOutside), or it reached from cells that are not watched into the
    /// mask.
    SeenOutside,
    /// Doubt: something lately travelled inside the mask, as far as what never teaches the
    /// mask: 4 cells. Cloth and plants stay in their place.
    Travelled,
    /// Doubt: from this frame on nobody knows whether the mask is what the user wants
    /// ([`MotionJudge::doubt_mask`](super::MotionJudge::doubt_mask)).
    MaskNotKnown,
    /// Doubt: the user has changed which cells are watched, so the frames before and after do not
    /// say the same.
    AreasChanged,
    /// Doubt: the mask covers too much of the picture
    /// ([`MaskUse::TooLarge`](super::MaskUse::TooLarge)).
    MaskTooLarge,
    /// The only doubt: something would filter the event, but the user does not want that
    /// for this camera ([`UserAreas::filter`](super::super::UserAreas::filter)). It
    /// goes to the engine as `EngineInput::FilterOff`.
    FilterOff,
    /// R4: something moved inside the mask as it usually does, and there was no
    /// doubt.
    UsualMotion,
    /// Something moved in at least 3 frames where the user does not watch, and what is watched
    /// showed nothing (ADR 0017 section 4, "not watched").
    NotWatched,
    /// Nothing to judge by was seen in time.
    NoEvidence,
}

impl Finding {
    /// Whether it says something only about events of the analysis.
    const fn needs_analysis(self) -> bool {
        matches!(self, Self::LightSeries | Self::OnlyDetector)
    }

    /// What the finding makes of the event. The only place that decides it.
    #[must_use]
    pub const fn verdict(self) -> Verdict {
        match self {
            Self::MovedOutside | Self::MuchLarger => Verdict::Real,
            Self::UsualMotion => Verdict::Filtered(FilterReason::UsualMotion),
            Self::NotWatched => Verdict::Filtered(FilterReason::NotWatched),
            Self::MissingFrames
            | Self::LightSeries
            | Self::OnlyDetector
            | Self::LightChange
            | Self::WideChange
            | Self::SeenOutside
            | Self::Travelled
            | Self::MaskNotKnown
            | Self::AreasChanged
            | Self::MaskTooLarge
            | Self::FilterOff
            | Self::NoEvidence => Verdict::None,
        }
    }

    /// What is left of it if the user did not want filtering (`is_off`): nothing filters then.
    pub(super) const fn heeding(self, is_off: bool) -> Self {
        if is_off && matches!(self.verdict(), Verdict::Filtered(_)) {
            Self::FilterOff
        } else {
            self
        }
    }

    /// A fixed name for the log.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MovedOutside => "moved_outside",
            Self::MuchLarger => "much_larger",
            Self::MissingFrames => "missing_frames",
            Self::LightSeries => "light_series",
            Self::OnlyDetector => "only_detector",
            Self::LightChange => "light_change",
            Self::WideChange => "wide_change",
            Self::SeenOutside => "seen_outside",
            Self::Travelled => "travelled",
            Self::MaskNotKnown => "mask_not_known",
            Self::AreasChanged => "areas_changed",
            Self::MaskTooLarge => "mask_too_large",
            Self::FilterOff => "filter_off",
            Self::UsualMotion => "usual_motion",
            Self::NotWatched => "not_watched",
            Self::NoEvidence => "no_evidence",
        }
    }
}

/// The findings so far, each with the newest frame from which on it holds.
///
/// A finding needs one or several frames. An event has it when the first of
/// these frames belongs to the event, so one number per finding answers for
/// every event, whenever it began.
#[derive(Debug, Clone)]
pub(super) struct Findings([(Finding, Option<u64>); 13]);

impl Findings {
    /// In the order in which they decide: what is real, then any doubt, then what
    /// may be hidden. [`Finding::NotWatched`] comes after all of them and counts from a later
    /// frame, so it is not among them. (R3 and R5 of ADR 0017, for light changes and streaks, will
    /// stand at the end. Until then both are doubt.)
    pub(super) const NONE: Self = Self([
        (Finding::MovedOutside, None),
        (Finding::MuchLarger, None),
        (Finding::MissingFrames, None),
        (Finding::LightSeries, None),
        (Finding::OnlyDetector, None),
        (Finding::LightChange, None),
        (Finding::WideChange, None),
        (Finding::SeenOutside, None),
        (Finding::Travelled, None),
        (Finding::MaskNotKnown, None),
        (Finding::AreasChanged, None),
        (Finding::MaskTooLarge, None),
        (Finding::UsualMotion, None),
    ]);

    /// `finding` holds for every event that includes frame `from`; `None` changes
    /// nothing.
    pub(super) fn add(&mut self, finding: Finding, from: Option<u64>) {
        for (_, newest) in self.0.iter_mut().filter(|(known, _)| *known == finding) {
            *newest = from.max(*newest);
        }
    }

    /// What decides an event whose frames begin with `first`. Frames that are missing
    /// before `resumed` do not count. `is_ours`: the analysis is among its sources.
    pub(super) fn since(&self, first: u64, resumed: u64, is_ours: bool) -> Option<Finding> {
        let mut found = self.0.iter().filter(|(finding, from)| {
            let first = match finding {
                Finding::MissingFrames => first.max(resumed),
                _ => first,
            };
            *from >= Some(first) && (is_ours || !finding.needs_analysis())
        });
        found.next().map(|(finding, _)| *finding)
    }
}
