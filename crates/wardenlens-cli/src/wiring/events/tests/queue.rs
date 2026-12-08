//! The write queue: coalescing, order, the soft and the hard limit (ADR 0007 section 6).

use super::super::queue::{HARD_LIMIT, SOFT_LIMIT, WriteQueue};
use super::*;

fn ids(batch: &[Transition]) -> Vec<u64> {
    batch.iter().map(|t| t.event.id().get()).collect()
}

#[test]
fn a_transition_for_a_queued_id_replaces_it_in_place_and_keeps_the_fifo_position() {
    let mut q = WriteQueue::default();
    q.submit(opened(1, 1));
    q.submit(opened(2, 2));
    q.submit(closed(3, 1));
    assert_eq!(q.len(), 2, "one entry per id");
    let batch = q.take_batch(10);
    assert_eq!(ids(&batch), [1, 2], "id 1 keeps its first position");
    assert_eq!(
        batch[0].change,
        Change::Closed,
        "and carries the newest transition"
    );
}

#[test]
fn an_older_transition_never_replaces_a_newer_one() {
    let mut q = WriteQueue::default();
    q.submit(closed(5, 1));
    q.submit(opened(4, 1));
    let batch = q.take_batch(10);
    assert_eq!(batch[0].change, Change::Closed);
    // The same seq replaces (a re-send of the latest is harmless and the newest wins).
    let mut q = WriteQueue::default();
    q.submit(opened(5, 1));
    q.submit(updated(5, 1));
    assert_eq!(q.take_batch(1)[0].change, Change::Updated);
}

/// TEST-9: every change at the soft limit, for an id that is queued and for one that is not.
#[test]
fn the_soft_limit_refuses_only_opened_and_updated_for_a_new_id() {
    for (change, known, accepted) in [
        (Change::Opened, false, false),
        (Change::Updated, false, false),
        (Change::Closed, false, true),
        (Change::Opened, true, true),
        (Change::Updated, true, true),
        (Change::Closed, true, true),
    ] {
        let mut q = WriteQueue::default();
        for i in 0..SOFT_LIMIT {
            q.submit(updated(1, u64::try_from(i).unwrap() + 1));
        }
        assert_eq!(q.len(), SOFT_LIMIT);
        let id = if known {
            1
        } else {
            u64::try_from(SOFT_LIMIT).unwrap() + 100
        };
        let before = q.counters().write_overflow;
        q.submit(tr(
            2,
            change,
            ev(
                id,
                "cam-a",
                T0,
                match change {
                    Change::Closed => Some((T0 + 5, EndReason::Stopped)),
                    _ => None,
                },
            ),
        ));
        let grew = q.len() > SOFT_LIMIT;
        let held = q
            .take_batch(SOFT_LIMIT + 1)
            .into_iter()
            .any(|t| t.event.id().get() == id && t.seq == 2);
        assert_eq!(held, accepted, "{change:?} known={known}");
        assert_eq!(grew, accepted && !known, "{change:?} known={known}");
        assert_eq!(
            q.counters().write_overflow - before,
            u64::from(!accepted),
            "{change:?} known={known}: the overflow is counted"
        );
    }
}

#[test]
fn the_hard_ceiling_drops_the_oldest_closed_and_counts_it() {
    let mut q = WriteQueue::default();
    for i in 0..HARD_LIMIT {
        q.submit(closed(1, u64::try_from(i).unwrap() + 1));
    }
    assert_eq!(
        q.len(),
        HARD_LIMIT,
        "a Closed is accepted above the soft limit"
    );
    assert_eq!(q.counters().lost_closed, 0);
    q.submit(closed(1, u64::try_from(HARD_LIMIT).unwrap() + 1));
    assert_eq!(q.len(), HARD_LIMIT, "bounded");
    assert_eq!(q.counters().lost_closed, 1);
    let first = q.take_batch(1);
    assert_eq!(ids(&first), [2], "the oldest (id 1) was the one dropped");
    let rest = q.take_batch(HARD_LIMIT + 1);
    assert_eq!(
        rest.last().map(|t| t.event.id().get()),
        Some(u64::try_from(HARD_LIMIT).unwrap() + 1),
        "the newest is kept"
    );
}

#[test]
fn take_batch_is_fifo_bounded_and_keeps_ids_in_flight_until_finished() {
    let mut q = WriteQueue::default();
    for i in 1..=5 {
        q.submit(opened(i, i));
    }
    let batch = q.take_batch(3);
    assert_eq!(ids(&batch), [1, 2, 3]);
    assert_eq!(q.len(), 2);
    let mut all: Vec<u64> = q.ids().map(EventId::get).collect();
    all.sort_unstable();
    assert_eq!(all, [1, 2, 3, 4, 5], "queued and in flight are all kept");
    assert!(!q.is_idle());
    q.finish(batch.iter().map(|t| t.event.id()));
    let mut all: Vec<u64> = q.ids().map(EventId::get).collect();
    all.sort_unstable();
    assert_eq!(all, [4, 5]);
    let rest = q.take_batch(10);
    q.finish(rest.iter().map(|t| t.event.id()));
    assert!(q.is_idle());
    assert_eq!(q.take_batch(10).len(), 0);
}

#[test]
fn a_new_transition_for_an_id_in_flight_queues_behind_it() {
    let mut q = WriteQueue::default();
    q.submit(opened(1, 1));
    let first = q.take_batch(1);
    q.submit(closed(2, 1));
    assert_eq!(
        q.len(),
        1,
        "queued again: the in-flight write is not replaced"
    );
    assert_eq!(first[0].change, Change::Opened);
    assert_eq!(q.take_batch(1)[0].change, Change::Closed);
}

/// A drop is reported once per increase, per kind.
#[test]
fn new_drops_are_reported_once_per_increase() {
    use super::super::queue::QueueCounters;
    use super::super::writer::new_drops;
    let c = |write_overflow, lost_closed| QueueCounters {
        write_overflow,
        lost_closed,
    };
    let mut seen = c(0, 0);
    assert_eq!(new_drops(c(0, 0), &mut seen), (false, false));
    assert_eq!(new_drops(c(2, 0), &mut seen), (true, false));
    assert_eq!(new_drops(c(2, 0), &mut seen), (false, false), "once");
    assert_eq!(new_drops(c(2, 1), &mut seen), (false, true));
    assert_eq!(new_drops(c(3, 2), &mut seen), (true, true));
}
