//! The verdict in the store (ticket #819, ADR 0017 section 6): migration 7, the `CHECK`s, the
//! verdict of an open row, a late verdict on a closed one, and the listing by verdict.

use wardenlens_core::events::{
    EndReason, Event, EventCursor, EventFilter, EventKind, EventLimit, EventShow, FilterReason,
    MAX_CURSOR_BYTES, PrunePolicy, Verdict,
};
use wardenlens_core::time::UnixMs;

use super::event_tests::*;
use super::*;
use crate::error::{CursorFault, IndexError};
use crate::migrate::MIGRATIONS;

/// `event` with `verdict`.
pub(super) fn judged(event: Event, verdict: Verdict) -> Event {
    let mut parts = event.into_parts();
    parts.verdict = verdict;
    Event::new(parts).unwrap()
}

pub(super) const FILTERED: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

/// Every verdict, every reason.
pub(super) fn verdicts() -> Vec<Verdict> {
    [Verdict::None, Verdict::Pending, Verdict::Real]
        .into_iter()
        .chain(FilterReason::ALL.map(Verdict::Filtered))
        .collect()
}

pub(super) fn verdict_of(idx: &Index, id: u64) -> Verdict {
    idx.get_event(eid(id)).unwrap().unwrap().verdict()
}

fn all() -> EventFilter {
    EventFilter::new(None, &[], None, None).unwrap()
}

/// The ids of the first page of at most `n` of `filter`, and its cursor.
fn page(
    idx: &Index,
    filter: &EventFilter,
    n: usize,
    after: Option<&EventCursor>,
) -> (Vec<u64>, Option<EventCursor>) {
    let page = idx
        .list_events(filter, EventLimit::new(n).unwrap(), after)
        .unwrap();
    let ids = page.items.iter().map(|e| e.id().get()).collect();
    (ids, page.next)
}

fn listed(idx: &Index, show: EventShow) -> Vec<u64> {
    page(idx, &all().with_show(show), 1000, None).0
}

// ---- migration 7 ------------------------------------------------------------------------------

/// The columns of version 6 of every event, as text.
fn old_columns(c: &rusqlite::Connection) -> Vec<String> {
    let mut s = c
        .prepare(
            "SELECT concat_ws('|', id, camera_id, kind, sources, started_at_ms, \
             ifnull(ended_at_ms, 'open'), ifnull(end_reason, '-'), updated_at_ms) \
             FROM events ORDER BY id",
        )
        .unwrap();
    s.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn a_version_6_index_migrates_with_every_row_unjudged_and_visible() {
    let f = fixture();
    {
        let idx = Index::open_with(&f.path, &MIGRATIONS[..6], || {}).unwrap();
        bulk(&idx, "cam1", T, 10, 300, false);
        bulk(&idx, "cam2", T, 10, 5, true);
        idx.conn
            .execute("UPDATE events SET kind = 2 + id % 7 WHERE id % 3 = 0", [])
            .unwrap();
    }
    let before = old_columns(&raw(&f.path));
    assert_eq!(before.len(), 305);
    let mut idx = Index::open(&f.path).unwrap();
    assert_eq!(old_columns(&idx.conn), before);
    let unjudged: i64 = idx
        .conn
        .query_row(
            "SELECT count(*) FROM events WHERE verdict = 0 AND filter_reason IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unjudged, 305);
    assert_eq!(verdict_of(&idx, 1), Verdict::None);
    // Today's listing, and the one without filtered events, have them all.
    assert_eq!(listed(&idx, EventShow::All).len(), 305);
    assert_eq!(listed(&idx, EventShow::Shown).len(), 305);
    assert_eq!(listed(&idx, EventShow::Filtered), Vec::<u64>::new());
    assert_eq!(counts(&idx), group_by(&idx));
    // Neither start-up nor retention touches one of the closed rows.
    idx.recover_open_events(ms(T + 1_000_000)).unwrap();
    idx.prune_events(&PrunePolicy::default(), ms(T)).unwrap();
    assert_eq!(old_columns(&idx.conn)[..300], before[..300]);
}

#[test]
fn a_build_of_version_6_refuses_a_version_7_index_and_leaves_it_alone() {
    let f = fixture();
    drop(Index::open_with(&f.path, &MIGRATIONS[..7], || {}).unwrap());
    let before = snapshot(f.dir.path());
    let err = Index::open_with(&f.path, &MIGRATIONS[..6], || {}).unwrap_err();
    assert!(
        matches!(
            err,
            IndexError::SchemaTooNew {
                found: 7,
                supported: 6
            }
        ),
        "{err:?}"
    );
    assert_eq!(before, snapshot(f.dir.path()));
}

#[test]
fn the_checks_tie_the_reason_to_filtered_and_a_verdict_to_motion() {
    let (_f, idx) = open_new();
    for kind in 1..=8i64 {
        for verdict in -1..=4i64 {
            for reason in [None, Some(0i64), Some(1), Some(3), Some(15), Some(16)] {
                let accepted = idx
                    .conn
                    .execute(
                        "INSERT INTO events (camera_id, kind, sources, started_at_ms, updated_at_ms, \
                         verdict, filter_reason) VALUES ('c', ?1, 1, ?2, ?2, ?3, ?4)",
                        rusqlite::params![kind, T, verdict, reason],
                    )
                    .is_ok();
                let want = match verdict {
                    0 => reason.is_none(),
                    1 | 2 => kind == 1 && reason.is_none(),
                    3 => kind == 1 && reason.is_some_and(|r| (1..=15).contains(&r)),
                    _ => false,
                };
                assert_eq!(accepted, want, "{kind} {verdict} {reason:?}");
            }
        }
    }
}

// ---- writing ------------------------------------------------------------------------------------

#[test]
fn every_verdict_round_trips_on_an_open_and_a_closed_event() {
    let (_f, mut idx) = open_new();
    let mut id = 0;
    for verdict in verdicts() {
        for event in [open(id + 1, "cam1", T), closed(id + 2, "cam1", T, T + 1000)] {
            let event = judged(event, verdict);
            idx.apply_event(&tr(event.clone())).unwrap();
            assert_eq!(idx.get_event(event.id()).unwrap(), Some(event));
        }
        id += 2;
    }
}

/// An open row takes whatever the engine says, except over `real`, also in the write that closes it.
#[test]
fn a_verdict_change_on_an_open_event_is_stored_and_real_is_final() {
    for from in verdicts() {
        for to in verdicts() {
            for close in [false, true] {
                let (_f, mut idx) = open_new();
                idx.apply_event(&tr(judged(open(1, "cam1", T), from)))
                    .unwrap();
                let next = if close {
                    closed(1, "cam1", T, T + 1000)
                } else {
                    open(1, "cam1", T)
                };
                idx.apply_event(&tr(judged(next.clone(), to))).unwrap();
                let want = if from == Verdict::Real { from } else { to };
                assert_eq!(
                    idx.get_event(eid(1)).unwrap(),
                    Some(judged(next, want)),
                    "{from:?} to {to:?}"
                );
            }
        }
    }
}

/// The statement and core's rule agree on every pair, and nothing but the verdict changes.
#[test]
fn a_late_verdict_changes_a_closed_row_exactly_as_core_allows_and_nothing_else() {
    for from in verdicts() {
        for to in verdicts() {
            let (_f, mut idx) = open_new();
            let stored = judged(closed(1, "cam1", T, T + 1000), from);
            idx.apply_event(&tr(stored.clone())).unwrap();
            idx.apply_event(&tr(closed(2, "cam1", T, T + 1000)))
                .unwrap();
            // Another end, reason and time of writing than what is stored: none of it may be taken.
            let mut late = ev(
                1,
                "cam1",
                EventKind::Motion,
                T,
                Some((T + 9000, EndReason::MaxDuration)),
            )
            .into_parts();
            late.verdict = to;
            idx.apply_event(&tr(Event::new(late).unwrap())).unwrap();
            let want = if from.may_become(to) { to } else { from };
            assert_eq!(
                idx.get_event(eid(1)).unwrap(),
                Some(judged(stored, want)),
                "{from:?} to {to:?}"
            );
            assert_eq!(verdict_of(&idx, 2), Verdict::None, "another event");
        }
    }
}

#[test]
fn a_stale_open_write_never_changes_the_verdict_of_a_closed_row() {
    let (_f, mut idx) = open_new();
    let row = judged(closed(1, "cam1", T, T + 1000), Verdict::Pending);
    idx.apply_event(&tr(row.clone())).unwrap();
    idx.apply_event(&tr(judged(open(1, "cam1", T), Verdict::Real)))
        .unwrap();
    assert_eq!(idx.get_event(eid(1)).unwrap(), Some(row));
}

/// Retention can delete a filtered event that the engine still holds. If it turns out to be real,
/// it must come back.
#[test]
fn a_late_verdict_on_a_row_that_retention_deleted_stores_the_event_again() {
    let (_f, mut idx) = open_new();
    for id in 1..=21u64 {
        idx.apply_event(&tr(judged(
            closed(id, "cam1", T + n(id), T + n(id) + 5),
            FILTERED,
        )))
        .unwrap();
    }
    idx.prune_events(&PrunePolicy::default(), ms(T)).unwrap();
    assert_eq!(idx.get_event(eid(1)).unwrap(), None);
    let real = judged(closed(1, "cam1", T + 1, T + 6), Verdict::Real);
    idx.apply_event(&tr(real.clone())).unwrap();
    assert_eq!(idx.get_event(eid(1)).unwrap(), Some(real));
    assert_eq!(counts(&idx), group_by(&idx));
}

#[test]
fn the_sweep_settles_the_verdict_of_what_it_closes() {
    let (_f, mut idx) = open_new();
    for (id, v) in (1u64..).zip(verdicts()) {
        idx.apply_event(&tr(judged(open(id, "cam1", T), v)))
            .unwrap();
    }
    idx.sweep_orphan_events(&[], ms(T + 1_000_000)).unwrap();
    for (id, v) in (1u64..).zip(verdicts()) {
        let e = idx.get_event(eid(id)).unwrap().unwrap();
        assert_eq!(e.end_reason(), Some(EndReason::Abandoned));
        let want = if v == Verdict::Real { v } else { Verdict::None };
        assert_eq!(e.verdict(), want, "{v:?}");
    }
}

#[test]
fn a_stored_verdict_or_reason_that_core_does_not_know_is_a_corrupt_row() {
    for (set, field) in [
        ("verdict = 4", "verdict"),
        ("verdict = -1", "verdict"),
        ("verdict = 3", "verdict"),
        ("filter_reason = 1", "verdict"),
        ("verdict = 3, filter_reason = 4", "verdict"),
        ("verdict = 3, filter_reason = 300", "filter_reason"),
        ("verdict = 1, kind = 2", "event"),
    ] {
        let (_f, mut idx) = open_new();
        idx.apply_event(&tr(closed(1, "cam1", T, T + 5))).unwrap();
        idx.conn
            .execute_batch(&format!(
                "PRAGMA ignore_check_constraints = ON; UPDATE events SET {set}"
            ))
            .unwrap();
        let got = idx.get_event(eid(1)).unwrap_err();
        assert!(
            matches!(got, IndexError::CorruptRow { id: 1, field: f } if f == field),
            "{set}: {got:?}"
        );
    }
}

// ---- listing ------------------------------------------------------------------------------------

/// Ids 1 to 6: one per verdict, closed; 7 to 12: the same, open.
fn one_of_each() -> (Fixture, Index) {
    let (f, mut idx) = open_new();
    for (id, v) in (1u64..).zip(verdicts()) {
        let start = T + n(id);
        idx.apply_event(&tr(judged(closed(id, "cam1", start, start + 5), v)))
            .unwrap();
        idx.apply_event(&tr(judged(open(id + 7, "cam2", start + 7), v)))
            .unwrap();
    }
    (f, idx)
}

#[test]
fn the_listing_has_all_events_or_leaves_out_or_selects_the_filtered_ones() {
    let (_f, idx) = one_of_each();
    assert_eq!(
        listed(&idx, EventShow::All),
        (1..=14).rev().collect::<Vec<_>>()
    );
    assert_eq!(listed(&idx, EventShow::Shown), [10, 9, 8, 3, 2, 1]);
    assert_eq!(
        listed(&idx, EventShow::Filtered),
        [14, 13, 12, 11, 7, 6, 5, 4]
    );
    for (camera, shown, filtered) in [
        ("cam1", [3, 2, 1], [7, 6, 5, 4]),
        ("cam2", [10, 9, 8], [14, 13, 12, 11]),
    ] {
        let f = EventFilter::new(Some(cam(camera)), &[], None, None).unwrap();
        let ids = |show| page(&idx, &f.clone().with_show(show), 10, None).0;
        assert_eq!(ids(EventShow::Shown), shown);
        assert_eq!(ids(EventShow::Filtered), filtered);
    }
}

#[test]
fn a_cursor_is_bound_to_the_choice_of_verdicts() {
    let (_f, idx) = one_of_each();
    for issued in EventShow::ALL {
        let (_, next) = page(&idx, &all().with_show(issued), 2, None);
        let next = next.unwrap();
        for used in EventShow::ALL {
            let got = idx.list_events(
                &all().with_show(used),
                EventLimit::new(2).unwrap(),
                Some(&next),
            );
            if used == issued {
                got.unwrap();
            } else {
                assert!(
                    matches!(
                        got,
                        Err(IndexError::InvalidCursor(CursorFault::WrongFilter))
                    ),
                    "{issued:?} used for {used:?}"
                );
            }
        }
    }
}

#[test]
fn an_unknown_cursor_version_is_malformed_and_the_longest_cursor_fits() {
    let hex = |text: &str| {
        let digit = |n: u8| char::from_digit(u32::from(n), 16).unwrap();
        let token = text
            .bytes()
            .flat_map(|b| [digit(b >> 4), digit(b & 15)])
            .collect();
        EventCursor::from_token(token).unwrap()
    };
    let (_f, idx) = one_of_each();
    let limit = EventLimit::new(2).unwrap();
    for version in ["e", "e0", "e2", "e2x", "e2a", "e2S", "e1s", "E1", ""] {
        let cursor = hex(&format!("{version}:{T}:1:510:::"));
        for show in EventShow::ALL {
            let got = idx.list_events(&all().with_show(show), limit, Some(&cursor));
            assert!(
                matches!(got, Err(IndexError::InvalidCursor(CursorFault::Malformed))),
                "{version:?}: {got:?}"
            );
        }
    }
    let longest = EventFilter::new(
        Some(cam(&"x".repeat(32))),
        &[],
        Some(UnixMs::MAX),
        Some(UnixMs::MAX),
    )
    .unwrap()
    .with_show(EventShow::Filtered);
    let at = crate::cursor::Position {
        started_at_ms: UnixMs::MAX.as_i64(),
        id: i64::MAX,
    };
    let cursor = crate::cursor::encode_event(&longest, at).unwrap();
    assert!(cursor.as_token().len() <= MAX_CURSOR_BYTES);
    assert_eq!(crate::cursor::decode_event(&longest, &cursor).unwrap(), at);
}

/// Retention runs between any two pages: what is left is listed once, in order.
#[test]
fn paging_while_rows_are_pruned_repeats_nothing_and_skips_nothing_that_remains() {
    for show in EventShow::ALL {
        for size in [1usize, 3, 7] {
            for prune_after in 0..12 {
                let (_f, mut idx) = open_new();
                // 50 filtered events and 25 others; the 30 oldest filtered ones will go.
                let batch: Vec<_> = (1..=75u64)
                    .map(|id| {
                        let v = if id % 3 == 0 { Verdict::Real } else { FILTERED };
                        let start = T + n(id / 2);
                        tr(judged(closed(id, "cam1", start, start + 5), v))
                    })
                    .collect();
                idx.apply_events(&batch).unwrap();
                let filter = all().with_show(show);
                let (mut seen, mut cursor, mut pages) = (Vec::new(), None, 0);
                loop {
                    let (ids, next) = page(&idx, &filter, size, cursor.as_ref());
                    seen.extend(ids);
                    if pages == prune_after {
                        let r = idx.prune_events(&PrunePolicy::default(), ms(T)).unwrap();
                        assert_eq!(r.filtered, 30);
                    }
                    pages += 1;
                    cursor = next;
                    if cursor.is_none() {
                        break;
                    }
                }
                assert!(
                    seen.windows(2).all(|w| w[0] > w[1]),
                    "{show:?} {size}: once each, newest first: {seen:?}"
                );
                for id in listed(&idx, show) {
                    assert!(seen.contains(&id), "{show:?} {size}: {id} was skipped");
                }
            }
        }
    }
}
