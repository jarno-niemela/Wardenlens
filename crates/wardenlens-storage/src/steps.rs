//! A plan as the steps the loop carries out: which row or file each action is about, and the move
//! that a deletion on the archive serves.

use std::collections::{HashMap, HashSet};

use wardenlens_core::storage::{Action, Plan, SegmentId};

/// Where the subject of an action is when the plan is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// A row of the hot tier.
    Hot,
    /// A row of the archive.
    Archive,
    /// A quarantined file of the archive: its position in the tick's listing.
    Quarantine(usize),
}

/// The subjects a plan may name, with their bytes. Anything else in a plan is never executed.
pub(crate) type Subjects = HashMap<SegmentId, (Place, u64)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Move a row of the hot tier. With `given_up` the archive cannot keep what comes in, so the
    /// segment, or an older one, is lost in any case.
    Move {
        given_up: bool,
    },
    /// Delete a row of the hot tier.
    DeleteHot,
    /// Delete a row of the archive. With `after_move` it is on the hot tier until this plan has
    /// moved it.
    DeleteArchived {
        after_move: bool,
    },
    DeleteQuarantined(usize),
}

/// Why something is deleted on the archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// Room for this move, of so many bytes.
    Move(SegmentId, u64),
    /// Room for moves that wait for a later tick.
    WaitingMoves,
    /// The archive's own floor.
    OwnFloor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) id: SegmentId,
    pub(crate) bytes: u64,
    pub(crate) kind: Kind,
    /// For a deletion on the archive.
    pub(crate) reason: Reason,
}

/// What of a plan must not run.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Limits {
    /// No move, and nothing on the archive.
    pub(crate) hold: bool,
    /// Give up no hot video: no deletion from the hot tier and no move the archive cannot keep.
    pub(crate) refuse_hot: bool,
}

/// The steps of `plan`, in its order. A deletion is left out with the move it serves.
///
/// When the plan deletes something unknown to `subjects` (the stand-in for rows that were not
/// loaded), it counted on space that will not be there: no move runs, and the known deletions make
/// room for the next tick.
pub(crate) fn steps(plan: &Plan, subjects: &Subjects, limits: Limits) -> Vec<Step> {
    let known = |a: &Action| match a {
        Action::MoveToArchive(id) | Action::Delete(id) => subjects.contains_key(id),
        _ => false,
    };
    let no_moves = !plan.actions.iter().all(known);
    let mut on_hot: HashSet<SegmentId> = subjects
        .iter()
        .filter(|(_, (place, _))| *place == Place::Hot)
        .map(|(id, _)| *id)
        .collect();
    let mut moves = 0_usize;
    let mut out: Vec<Step> = Vec::new();
    // Deletions whose move comes later in the list; after the last move, the archive's own.
    let mut waiting: Vec<Step> = Vec::new();
    for action in &plan.actions {
        let (Action::MoveToArchive(id) | Action::Delete(id)) = *action else {
            continue;
        };
        let Some(&(place, bytes)) = subjects.get(&id) else {
            continue;
        };
        let step = |kind| Step {
            id,
            bytes,
            kind,
            reason: Reason::OwnFloor,
        };
        if matches!(action, Action::MoveToArchive(_)) {
            on_hot.remove(&id);
            moves = moves.saturating_add(1);
            let made_for_it = std::mem::take(&mut waiting);
            let given_up = moves > plan.kept_moves;
            if limits.hold || (limits.refuse_hot && given_up) {
                continue;
            }
            let reason = if no_moves {
                Reason::WaitingMoves
            } else {
                Reason::Move(id, bytes)
            };
            out.extend(made_for_it.into_iter().map(|s| Step { reason, ..s }));
            if !no_moves {
                out.push(step(Kind::Move { given_up }));
            }
            continue;
        }
        match place {
            Place::Hot if on_hot.remove(&id) => {
                if !limits.refuse_hot {
                    out.push(step(Kind::DeleteHot));
                }
            }
            Place::Hot => waiting.push(step(Kind::DeleteArchived { after_move: true })),
            Place::Archive => waiting.push(step(Kind::DeleteArchived { after_move: false })),
            Place::Quarantine(at) => waiting.push(step(Kind::DeleteQuarantined(at))),
        }
    }
    if !limits.hold {
        out.append(&mut waiting);
    }
    out
}

/// Bytes of hot video that a plan gives up: deleted, or moved into an archive that cannot keep them.
pub(crate) fn given_up_bytes(steps: &[Step]) -> u64 {
    let given_up = |s: &&Step| matches!(s.kind, Kind::DeleteHot | Kind::Move { given_up: true });
    steps
        .iter()
        .filter(given_up)
        .fold(0, |sum, s| sum.saturating_add(s.bytes))
}

/// Put the deletion `first` before `todo`, in place of that segment's move and what serves it.
pub(crate) fn delete_before_moves(todo: &mut Vec<Step>, first: Step) {
    let serves = |s: &Step| matches!(s.reason, Reason::Move(id, _) if id == first.id);
    todo.retain(|s| s.id != first.id && !serves(s));
    todo.insert(0, first);
}

#[cfg(test)]
mod tests {
    use super::*;
    use wardenlens_core::storage::{
        ArchiveState, PlanInput, Policy, StoredSegment, Tier, VolumeSpace, plan,
    };
    use wardenlens_core::time::{DurationMs, Timestamp};

    /// Ids 0 to 3 are in the archive, 4 to 8 on the hot tier, 10 bytes each.
    fn rows() -> Vec<StoredSegment> {
        (0..9_u64)
            .map(|i| StoredSegment {
                id: SegmentId::new(i),
                tier: if i < 4 { Tier::Archive } else { Tier::Hot },
                bytes: 10,
                ended_at: Timestamp::from_unix_millis(i64::try_from(i).unwrap()),
            })
            .collect()
    }

    fn planned(hot_free: u64, archive_free: u64) -> Plan {
        let space = |free_bytes| VolumeSpace {
            capacity_bytes: 1000,
            free_bytes,
        };
        plan(&PlanInput {
            hot: space(hot_free),
            archive: ArchiveState::Available(space(archive_free)),
            segments: &rows(),
            now: Timestamp::from_unix_millis(0),
            policy: Policy {
                hot_max_age: DurationMs::from_millis(u64::MAX),
                emergency_reserve_bytes: 0,
                ..Policy::default()
            },
            ingested_bytes: 30,
            rolling_budget: None,
            rolling_ceiling: None,
        })
        .unwrap()
    }

    fn subjects() -> Subjects {
        rows()
            .iter()
            .map(|s| {
                let place = if s.tier == Tier::Hot {
                    Place::Hot
                } else {
                    Place::Archive
                };
                (s.id, (place, s.bytes))
            })
            .collect()
    }

    /// `(id, kind, reason)` in short: `m4` moves 4, `a0>4` deletes 0 for 4, `a0` for the floor,
    /// `a0?` for waiting moves, `p4` is 4 deleted after its own move, `h4` is deleted from hot.
    fn short(steps: &[Step]) -> Vec<String> {
        let one = |s: &Step| {
            let kind = match s.kind {
                Kind::Move { .. } => "m",
                Kind::DeleteHot => "h",
                Kind::DeleteArchived { after_move: true } => "p",
                Kind::DeleteArchived { after_move: false } => "a",
                Kind::DeleteQuarantined(_) => "q",
            };
            let reason = match s.reason {
                Reason::Move(id, bytes) => {
                    assert_eq!(bytes, 10);
                    format!(">{}", id.as_u64())
                }
                Reason::WaitingMoves => "?".to_owned(),
                Reason::OwnFloor => String::new(),
            };
            format!("{kind}{}{reason}", s.id.as_u64())
        };
        steps.iter().map(one).collect()
    }

    #[test]
    fn a_deletion_names_the_move_it_serves_or_the_archives_floor() {
        let s = steps(&planned(240, 240), &subjects(), Limits::default());
        assert_eq!(short(&s), ["a0>4", "m4", "a1>5", "m5", "a2", "a3"]);
    }

    #[test]
    fn a_deletion_put_first_replaces_the_move_and_what_made_room_for_it() {
        let mut s = steps(&planned(240, 240), &subjects(), Limits::default());
        let hot = Step {
            id: SegmentId::new(4),
            bytes: 10,
            kind: Kind::DeleteHot,
            reason: Reason::OwnFloor,
        };
        delete_before_moves(&mut s, hot);
        assert_eq!(short(&s), ["h4", "a1>5", "m5", "a2", "a3"]);
    }

    #[test]
    fn a_hold_keeps_everything_on_the_archive_back() {
        let hold = Limits {
            hold: true,
            refuse_hot: false,
        };
        assert_eq!(steps(&planned(240, 240), &subjects(), hold), []);
        // The archive takes nothing: the hot tier's own deletions stay.
        let s = steps(&planned(240, 100), &subjects(), hold);
        assert_eq!(short(&s), ["h4", "h5"]);
    }

    #[test]
    fn a_refusal_drops_only_what_the_archive_cannot_keep() {
        // The floor cannot be reached and the archive has room for 10: 20 more are given up.
        let plan = planned(0, 220);
        assert_eq!(plan.kept_moves, 1);
        let all = steps(&plan, &subjects(), Limits::default());
        assert_eq!(given_up_bytes(&all), 20);
        assert_eq!(
            all.iter()
                .filter(|s| matches!(s.kind, Kind::Move { .. }))
                .count(),
            3
        );
        let refuse = Limits {
            hold: false,
            refuse_hot: true,
        };
        let kept = steps(&plan, &subjects(), refuse);
        assert_eq!(
            kept.iter()
                .filter(|s| matches!(s.kind, Kind::Move { .. }))
                .count(),
            1
        );
        assert_eq!(given_up_bytes(&kept), 0);
        // Without room on the archive the hot tier deletes, unless that is refused.
        let plan = planned(0, 100);
        let all = steps(&plan, &subjects(), Limits::default());
        assert_eq!(short(&all), ["h4", "h5", "h6"]);
        assert_eq!(given_up_bytes(&all), 30);
        assert_eq!(steps(&plan, &subjects(), refuse), []);
    }

    #[test]
    fn what_passed_through_is_marked_as_deleted_after_its_move() {
        // Room for 10 and four segments to give up: the first is deleted again in its turn.
        let mut plan = planned(240, 240);
        plan.actions = [(true, 4), (false, 0), (true, 5), (false, 4), (true, 6)]
            .map(|(is_move, id)| {
                let id = SegmentId::new(id);
                if is_move {
                    Action::MoveToArchive(id)
                } else {
                    Action::Delete(id)
                }
            })
            .to_vec();
        let s = steps(&plan, &subjects(), Limits::default());
        assert_eq!(short(&s), ["m4", "a0>5", "m5", "p4>6", "m6"]);
    }

    #[test]
    fn with_an_unknown_deletion_no_move_runs_and_the_known_ones_make_room() {
        let mut known = subjects();
        known.remove(&SegmentId::new(3));
        let s = steps(&planned(240, 240), &known, Limits::default());
        assert_eq!(short(&s), ["a0?", "a1?", "a2"]);
    }
}
