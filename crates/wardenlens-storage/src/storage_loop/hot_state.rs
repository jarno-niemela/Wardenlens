//! What a plan's hot state means for the operator, and the rolling budget fed back to the next plan.

use wardenlens_core::storage::{ArchiveStatus, HotState};

/// Whether the plan's hot state calls for an operator alert: `RollingBuffer`, and `Unsatisfiable`
/// while the archive is not `Available` (the buffer is rolling but this tick deleted nothing),
/// and `Unsatisfiable` whenever the floor raised by the emergency reserve is unreachable,
/// whatever the archive state.
pub(super) const fn needs_hot_alert(
    hot: HotState,
    archive: ArchiveStatus,
    reserve_floor_unreachable: bool,
) -> bool {
    match hot {
        HotState::RollingBuffer => true,
        HotState::Unsatisfiable => {
            reserve_floor_unreachable || !matches!(archive, ArchiveStatus::Available)
        }
        _ => false,
    }
}

/// The budget and ceiling to feed back: both or neither, and the budget never above the ceiling,
/// whatever the planner returned. The ceiling is the seed captured when the buffer was entered
/// (the hot video held before that tick's ingest); the budget may ratchet below it and recover
/// up to it.
pub(super) fn capped_budget(
    budget: Option<u64>,
    ceiling: Option<u64>,
) -> (Option<u64>, Option<u64>) {
    match (budget, ceiling) {
        (Some(b), Some(c)) => (Some(b.min(c)), Some(c)),
        _ => (None, None),
    }
}

#[cfg(test)]
mod reserve_tests {
    use super::*;

    #[test]
    fn hot_alert_covers_the_rolling_buffer_and_an_unsatisfiable_floor_without_an_archive() {
        use ArchiveStatus as A;
        for hot in [
            HotState::Ok,
            HotState::Unsatisfiable,
            HotState::RollingBuffer,
        ] {
            for archive in [
                A::Available,
                A::Unavailable,
                A::Unusable,
                A::Full,
                A::BelowFloor,
            ] {
                for raised in [false, true] {
                    let want = match hot {
                        HotState::RollingBuffer => true,
                        HotState::Unsatisfiable => raised || archive != A::Available,
                        _ => false,
                    };
                    assert_eq!(
                        needs_hot_alert(hot, archive, raised),
                        want,
                        "{hot:?} {archive:?} {raised}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_fed_back_budget_is_capped_at_the_ceiling_and_travels_with_it() {
        assert_eq!(capped_budget(Some(5), Some(9)), (Some(5), Some(9)));
        assert_eq!(capped_budget(Some(20), Some(9)), (Some(9), Some(9)));
        assert_eq!(capped_budget(Some(0), Some(0)), (Some(0), Some(0)));
        assert_eq!(capped_budget(None, None), (None, None));
        assert_eq!(capped_budget(Some(5), None), (None, None));
        assert_eq!(capped_budget(None, Some(5)), (None, None));
    }
}
