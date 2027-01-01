//! The events store (ticket #312, ADR 0007 section 8): the migration, the `CHECK`s, the monotonic
//! upsert (W5, W6), the heartbeat, start-up recovery, the orphan sweep (W7), `next_id` and the
//! statement size of every bulk write.

use wardenlens_core::events::{
    Change, EndReason, Event, EventEnd, EventId, EventKind, EventParts, EventSource, EventSources,
    MAX_ENGINE_KEYS, Transition,
};
use wardenlens_core::storage::SegmentIndex;
use wardenlens_core::time::UnixMs;

use super::*;
use crate::error::IndexError;
use crate::migrate::MIGRATIONS;
use crate::{CountRepair, EVENT_BATCH_ROWS, SWEEP_STALE_MS, sql};

/// A time on the event time line: 2023-11-14, inside the schema's bounds.
pub(super) const T: i64 = BASE;

/// A small count as an `i64` (a failure would be a bad test).
pub(super) fn n<T: TryInto<i64>>(x: T) -> i64 {
    x.try_into().ok().unwrap()
}

pub(super) fn ms(n: i64) -> UnixMs {
    UnixMs::new(n).unwrap()
}

pub(super) fn eid(n: u64) -> EventId {
    EventId::new(n).unwrap()
}

/// An event: `end` is `Some((end, reason))` for a closed one. Sources are `Onvif`.
pub(super) fn ev(
    id: u64,
    camera: &str,
    kind: EventKind,
    start: i64,
    end: Option<(i64, EndReason)>,
) -> Event {
    let (end, updated) = match end {
        None => (EventEnd::Open, start),
        Some((at, reason)) => (EventEnd::Closed { at: ms(at), reason }, at),
    };
    Event::new(EventParts {
        id: eid(id),
        camera: cam(camera),
        kind,
        sources: EventSources::of(EventSource::Onvif),
        started_at: ms(start),
        end,
        updated_at: ms(updated),
        verdict: wardenlens_core::events::Verdict::None,
    })
    .unwrap()
}

pub(super) fn open(id: u64, camera: &str, start: i64) -> Event {
    ev(id, camera, EventKind::Motion, start, None)
}

pub(super) fn closed(id: u64, camera: &str, start: i64, end: i64) -> Event {
    ev(
        id,
        camera,
        EventKind::Motion,
        start,
        Some((end, EndReason::Stopped)),
    )
}

pub(super) fn tr(event: Event) -> Transition {
    Transition {
        seq: 1,
        change: Change::Updated,
        event,
    }
}

/// The write transactions run so far: the generation bumps once per committed transaction.
pub(super) fn generation(idx: &Index) -> i64 {
    idx.conn
        .query_row("SELECT generation FROM index_meta WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap()
}

pub(super) fn n_rows(idx: &Index) -> i64 {
    idx.conn
        .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap()
}

pub(super) fn counts(idx: &Index) -> Vec<(String, i64)> {
    let mut s = idx
        .conn
        .prepare("SELECT camera_id, n FROM event_counts WHERE n != 0 ORDER BY camera_id")
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

pub(super) fn group_by(idx: &Index) -> Vec<(String, i64)> {
    let mut s = idx
        .conn
        .prepare("SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id ORDER BY camera_id")
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Inserts raw closed rows for `camera` starting at `start`, one per `step` ms, `n` of them, in one
/// statement (ids ascend with the start).
pub(super) fn bulk(idx: &Index, camera: &str, start: i64, step: i64, n: i64, open_rows: bool) {
    idx.conn
        .execute(
            "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < ?4) \
             INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms) \
             SELECT ?1, 1, 1, ?2 + i * ?3, CASE WHEN ?5 THEN NULL ELSE ?2 + i * ?3 + 1000 END, \
             CASE WHEN ?5 THEN NULL ELSE 1 END, ?2 + i * ?3 + 1000 FROM s WHERE i < ?4",
            rusqlite::params![camera, start, step, n, open_rows],
        )
        .unwrap();
}

fn open_count(idx: &Index) -> i64 {
    idx.conn
        .query_row(
            "SELECT count(*) FROM events WHERE ended_at_ms IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

fn ids_of(idx: &Index, sql_text: &str) -> Vec<i64> {
    let mut s = idx.conn.prepare(sql_text).unwrap();
    s.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

// ---- migration ------------------------------------------------------------------------------

#[test]
fn migration_5_adds_the_events_tables_to_a_version_4_index() {
    let f = fixture();
    let mut idx = Index::open_with(&f.path, &MIGRATIONS[..4], || {}).unwrap();
    // A row of an older table survives the step.
    idx.insert(
        &rec("cam1", BASE, 1000, 5, 1),
        wardenlens_core::storage::Tier::Hot,
    )
    .unwrap();
    drop(idx);
    assert_eq!(
        raw(&f.path)
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        4
    );
    let mut idx = Index::open(&f.path).unwrap();
    assert_eq!(
        idx.conn
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        11
    );
    assert_eq!(n_rows(&idx), 0);
    assert_eq!(idx.bytes_by_tier().unwrap().hot.segments, 1);
    idx.apply_event(&tr(open(1, "cam1", T))).unwrap();
    assert_eq!(counts(&idx), vec![("cam1".to_owned(), 1)]);
    // The three indexes, the counter table and both triggers exist.
    for name in [
        "events_camera_start",
        "events_start",
        "events_open",
        "event_counts",
        "events_count_ins",
        "events_count_del",
    ] {
        let n: i64 = idx
            .conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = ?1",
                [name],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "{name}");
    }
}

#[test]
fn migration_5_counts_rows_that_already_exist() {
    // Run the migration script over a version-4 schema that already has an `events` table is not
    // possible; instead check the script's own seeding statement on a populated table.
    let (_f, idx) = open_new();
    bulk(&idx, "cam1", T, 10_000, 7, false);
    idx.conn.execute("DELETE FROM event_counts", []).unwrap();
    idx.conn
        .execute(
            "INSERT INTO event_counts SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id",
            [],
        )
        .unwrap();
    assert!(MIGRATIONS[4].sql.contains(
        "INSERT INTO event_counts SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id;"
    ));
    assert_eq!(counts(&idx), group_by(&idx));
}

#[test]
fn a_read_only_open_of_a_version_4_index_reports_needs_migration() {
    let f = fixture();
    drop(Index::open_with(&f.path, &MIGRATIONS[..4], || {}).unwrap());
    let before = snapshot(f.dir.path());
    assert!(matches!(
        Index::open_read_only(&f.path).err(),
        Some(IndexError::NeedsMigration)
    ));
    assert_eq!(before, snapshot(f.dir.path()));
}

// ---- CHECK constraints (every row of the table must be refused) -------------------------------

#[test]
fn the_checks_refuse_what_the_adr_lists_and_accept_the_edges() {
    let (_f, idx) = open_new();
    let ins = "INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms) \
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
    let run =
        |cam: &str, kind: i64, src: i64, st: i64, en: Option<i64>, rs: Option<i64>, up: i64| {
            idx.conn
                .execute(ins, rusqlite::params![cam, kind, src, st, en, rs, up])
                .is_ok()
        };
    // (camera, kind, sources, start, end, reason, updated, accepted)
    #[expect(clippy::type_complexity, reason = "one literal table")]
    let table: &[(&str, i64, i64, i64, Option<i64>, Option<i64>, i64, bool)] = &[
        ("c", 1, 1, T, None, None, T, true),
        ("c", 8, 15, T, Some(T + 3_600_000), Some(5), T, true), // kind 8, all sources, 1 h, reason 5
        ("c", 0, 1, T, None, None, T, false),                   // unknown kind 0
        ("c", 9, 1, T, None, None, T, false),                   // unknown kind 9
        ("c", -1, 1, T, None, None, T, false),
        ("c", 1, 0, T, None, None, T, false), // no source
        ("c", 1, 16, T, None, None, T, false),
        ("c", 1, 1, T, Some(T - 1), Some(1), T, false), // ended before started
        ("c", 1, 1, T, Some(T), Some(1), T, true),      // zero duration
        ("c", 1, 1, T, Some(T + 3_600_001), Some(1), T, false), // over an hour
        ("c", 1, 1, T, Some(T + 1), None, T, false),    // end without reason
        ("c", 1, 1, T, None, Some(1), T, false),        // reason without end
        ("c", 1, 1, T, Some(T + 1), Some(0), T, false),
        ("c", 1, 1, T, Some(T + 1), Some(6), T, false),
        ("c", 1, 1, T, None, None, T - 1, false), // updated before started
        (
            "c",
            1,
            1,
            946_684_799_999,
            None,
            None,
            946_684_799_999,
            false,
        ), // before 2000
        (
            "c",
            1,
            1,
            946_684_800_000,
            None,
            None,
            946_684_800_000,
            true,
        ),
        (
            "c",
            1,
            1,
            4_102_444_800_000,
            None,
            None,
            4_102_444_800_000,
            false,
        ), // after 2099
        (
            "c",
            1,
            1,
            4_102_444_799_999,
            None,
            None,
            4_102_444_799_999,
            true,
        ),
        ("", 1, 1, T, None, None, T, false), // empty camera
        (&"x".repeat(33), 1, 1, T, None, None, T, false),
        (&"x".repeat(32), 1, 1, T, None, None, T, true),
    ];
    for (i, (c, k, s, st, en, rs, up, ok)) in table.iter().enumerate() {
        assert_eq!(
            run(c, *k, *s, *st, *en, *rs, *up),
            *ok,
            "row {i}: {table:?}"
        );
    }
    // The core's codes and the CHECK range agree (TEST-9).
    for kind in EventKind::ALL {
        let ok = kind.event_code().is_some();
        let code = i64::from(kind.event_code().unwrap_or(0));
        assert_eq!(run("k", code, 1, T, None, None, T), ok, "{kind:?}");
    }
    for reason in EndReason::ALL {
        assert!(
            run("r", 1, 1, T, Some(T), Some(i64::from(reason.code())), T),
            "{reason:?}"
        );
    }
}

#[test]
fn a_close_that_would_break_a_check_is_a_typed_constraint_error() {
    let (_f, mut idx) = open_new();
    idx.apply_event(&tr(open(1, "cam1", T))).unwrap();
    // The same id closed more than an hour after the STORED start: the row's CHECK refuses it.
    let bad = ev(
        1,
        "cam1",
        EventKind::Motion,
        T + 10,
        Some((T + 3_600_010, EndReason::Stopped)),
    );
    let before = generation(&idx);
    let err = idx.apply_event(&tr(bad)).unwrap_err();
    assert!(
        matches!(err, IndexError::Constraint { op: "apply event" }),
        "{err:?}"
    );
    assert_eq!(generation(&idx), before, "rolled back");
    assert!(idx.get_event(eid(1)).unwrap().unwrap().is_open());
}

// ---- apply_events (the writer's batch, #315) ---------------------------------------------------

#[test]
fn a_batch_is_one_transaction_in_order_and_equals_the_single_applies() {
    let (_f, mut idx) = open_new();
    let (_g, mut single) = open_new();
    let batch = vec![
        tr(open(1, "cam1", T)),
        tr(open(2, "cam2", T + 10)),
        // Same id again, later in the batch: the close wins, as with two single applies.
        tr(closed(1, "cam1", T, T + 4000)),
    ];
    let before = generation(&idx);
    idx.apply_events(&batch).unwrap();
    assert_eq!(generation(&idx), before + 1, "one commit for the batch");
    for t in &batch {
        single.apply_event(t).unwrap();
    }
    for id in [1, 2] {
        assert_eq!(
            idx.get_event(eid(id)).unwrap(),
            single.get_event(eid(id)).unwrap()
        );
    }
    assert_eq!(counts(&idx), counts(&single));
}

#[test]
fn an_empty_batch_takes_no_lock_and_a_refused_entry_refuses_the_whole_batch() {
    let (_f, mut idx) = open_new();
    let g = generation(&idx);
    idx.apply_events(&[]).unwrap();
    assert_eq!(generation(&idx), g, "an empty batch writes nothing");
    idx.apply_event(&tr(open(1, "cam1", T))).unwrap();
    let g = generation(&idx);
    let bad = ev(
        1,
        "cam1",
        EventKind::Motion,
        T + 10,
        Some((T + 3_600_010, EndReason::Stopped)),
    );
    let batch = [tr(open(2, "cam1", T + 5)), tr(bad)];
    let err = idx.apply_events(&batch).unwrap_err();
    assert!(matches!(err, IndexError::Constraint { .. }), "{err:?}");
    assert_eq!(generation(&idx), g, "rolled back");
    assert_eq!(idx.get_event(eid(2)).unwrap(), None, "nothing of the batch");
}

// ---- apply (W5, W6) ---------------------------------------------------------------------------

#[test]
fn insert_open_then_close_round_trips() {
    let (_f, mut idx) = open_new();
    let o = open(7, "cam1", T);
    idx.apply_event(&tr(o.clone())).unwrap();
    assert_eq!(idx.get_event(eid(7)).unwrap(), Some(o));
    let c = ev(
        7,
        "cam1",
        EventKind::Motion,
        T,
        Some((T + 4000, EndReason::Stopped)),
    );
    idx.apply_event(&tr(c.clone())).unwrap();
    assert_eq!(idx.get_event(eid(7)).unwrap(), Some(c));
    assert_eq!(idx.get_event(eid(8)).unwrap(), None);
}

#[test]
fn every_kind_source_set_and_reason_round_trips_through_core_codes() {
    let (_f, mut idx) = open_new();
    let mut id = 0;
    for kind in EventKind::ALL.into_iter().filter(|k| k.is_event_kind()) {
        for bits in 1u8..=15 {
            for reason in EndReason::ALL {
                id += 1;
                let e = Event::new(EventParts {
                    id: eid(id),
                    camera: cam("cam1"),
                    kind,
                    sources: EventSources::from_bits(bits).unwrap(),
                    started_at: ms(T),
                    end: EventEnd::Closed {
                        at: ms(T + 5),
                        reason,
                    },
                    updated_at: ms(T + 5),
                    verdict: wardenlens_core::events::Verdict::None,
                })
                .unwrap();
                idx.apply_event(&tr(e.clone())).unwrap();
                assert_eq!(idx.get_event(eid(id)).unwrap(), Some(e));
            }
        }
    }
}

#[test]
fn an_update_ors_the_sources_and_raises_updated_at_but_keeps_the_start() {
    let (_f, mut idx) = open_new();
    idx.apply_event(&tr(open(1, "cam1", T))).unwrap();
    let mut p = open(1, "cam1", T).into_parts();
    p.sources = EventSources::of(EventSource::Cgi);
    p.updated_at = ms(T + 1000);
    idx.apply_event(&tr(Event::new(p).unwrap())).unwrap();
    let got = idx.get_event(eid(1)).unwrap().unwrap();
    assert_eq!(got.sources().bits(), 5);
    assert_eq!(got.updated_at(), ms(T + 1000));
    assert!(got.is_open());
    // An older write never lowers updated_at.
    let mut p = open(1, "cam1", T).into_parts();
    p.updated_at = ms(T + 10);
    idx.apply_event(&tr(Event::new(p).unwrap())).unwrap();
    assert_eq!(
        idx.get_event(eid(1)).unwrap().unwrap().updated_at(),
        ms(T + 1000)
    );
}

#[test]
fn an_open_row_never_changes_camera_kind_or_start() {
    let (_f, mut idx) = open_new();
    idx.apply_event(&tr(open(1, "cam1", T))).unwrap();
    let other = ev(1, "cam2", EventKind::Person, T + 500, None);
    idx.apply_event(&tr(other)).unwrap();
    let got = idx.get_event(eid(1)).unwrap().unwrap();
    assert_eq!(got.camera(), &cam("cam1"));
    assert_eq!(got.kind(), EventKind::Motion);
    assert_eq!(got.started_at(), ms(T));
}

#[test]
fn w6_a_closed_row_is_never_touched_by_a_stale_write() {
    let (_f, mut idx) = open_new();
    let first = ev(
        1,
        "cam1",
        EventKind::Motion,
        T,
        Some((T + 5000, EndReason::Stopped)),
    );
    idx.apply_event(&tr(first.clone())).unwrap();
    let gen_before = generation(&idx);
    // A stale Updated, then a second Closed with a later time and another reason.
    let stale = open(1, "cam1", T);
    idx.apply_event(&tr(stale)).unwrap();
    let mut p = first.clone().into_parts();
    p.sources = EventSources::of(EventSource::Baichuan);
    idx.apply_event(&tr(Event::new(p).unwrap())).unwrap();
    let second = ev(
        1,
        "cam1",
        EventKind::Motion,
        T,
        Some((T + 9000, EndReason::MaxDuration)),
    );
    idx.apply_event(&tr(second)).unwrap();
    assert_eq!(idx.get_event(eid(1)).unwrap(), Some(first));
    assert!(
        generation(&idx) > gen_before,
        "each apply is a transaction, but changes nothing"
    );
}

#[test]
fn w6_a_real_close_over_an_abandoned_row_is_refused() {
    let (_f, mut idx) = open_new();
    let abandoned = ev(
        3,
        "cam1",
        EventKind::Motion,
        T,
        Some((T + 3000, EndReason::Abandoned)),
    );
    idx.apply_event(&tr(abandoned.clone())).unwrap();
    let real = ev(
        3,
        "cam1",
        EventKind::Motion,
        T,
        Some((T + 3500, EndReason::Stopped)),
    );
    idx.apply_event(&tr(real)).unwrap();
    assert_eq!(
        idx.get_event(eid(3)).unwrap().unwrap().end_reason(),
        Some(EndReason::Abandoned)
    );
}

#[test]
fn w5_a_backward_clock_step_is_clamped_by_the_upsert() {
    // `Event` cannot hold updated < started, so the clamp is shown on the statement itself: the
    // write's wall clock (?8) is 40 s before the event's start.
    let (_f, idx) = open_new();
    idx.conn
        .execute(
            sql::UPSERT_EVENT,
            rusqlite::params![
                1,
                "cam1",
                1,
                1,
                T + 50_000,
                None::<i64>,
                None::<i64>,
                T + 10_000,
                0,
                None::<i64>
            ],
        )
        .unwrap();
    let up: i64 = idx
        .conn
        .query_row("SELECT updated_at_ms FROM events WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(up, T + 50_000);
    // And it can still be closed afterwards.
    idx.conn
        .execute(
            sql::UPSERT_EVENT,
            rusqlite::params![
                1,
                "cam1",
                1,
                1,
                T + 50_000,
                T + 51_000,
                1,
                T + 51_000,
                0,
                None::<i64>
            ],
        )
        .unwrap();
    assert!(
        idx.conn
            .query_row("SELECT ended_at_ms FROM events WHERE id = 1", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .unwrap()
            .is_some()
    );
}

// ---- touch ------------------------------------------------------------------------------------

#[test]
fn touch_raises_open_rows_only_and_never_lowers() {
    let (_f, mut idx) = open_new();
    idx.apply_event(&tr(open(1, "cam1", T))).unwrap();
    idx.apply_event(&tr(open(2, "cam1", T))).unwrap();
    idx.apply_event(&tr(closed(3, "cam1", T, T + 100))).unwrap();
    idx.touch_events(&[eid(1), eid(3), eid(99)], ms(T + 30_000))
        .unwrap();
    let up = |id| idx.get_event(eid(id)).unwrap().unwrap().updated_at();
    assert_eq!(up(1), ms(T + 30_000));
    assert_eq!(up(2), ms(T), "not in the list");
    assert_eq!(up(3), ms(T + 100), "closed rows are ignored");
    idx.touch_events(&[eid(1)], ms(T + 10)).unwrap();
    assert_eq!(
        idx.get_event(eid(1)).unwrap().unwrap().updated_at(),
        ms(T + 30_000)
    );
}

#[test]
fn touch_with_no_ids_takes_no_lock_and_the_id_cap_is_exact() {
    let (_f, mut idx) = open_new();
    let g = generation(&idx);
    idx.touch_events(&[], ms(T)).unwrap();
    assert_eq!(generation(&idx), g);
    let ok: Vec<EventId> = (1..=MAX_ENGINE_KEYS as u64).map(eid).collect();
    idx.touch_events(&ok, ms(T)).unwrap();
    assert_eq!(generation(&idx), g + 1, "all ids in one transaction");
    let too_many: Vec<EventId> = (1..=MAX_ENGINE_KEYS as u64 + 1).map(eid).collect();
    let err = idx.touch_events(&too_many, ms(T)).unwrap_err();
    assert!(
        matches!(err, IndexError::InvalidRecord { field: "ids" }),
        "{err:?}"
    );
}

// ---- recover_open -----------------------------------------------------------------------------

#[test]
fn recover_open_closes_every_open_row_as_restart_at_min_updated_or_start_plus_an_hour() {
    let (_f, mut idx) = open_new();
    idx.apply_event(&tr(open(1, "cam1", T))).unwrap();
    idx.apply_event(&tr(open(2, "cam1", T))).unwrap();
    idx.apply_event(&tr(closed(3, "cam2", T, T + 10))).unwrap();
    idx.touch_events(&[eid(1)], ms(T + 40_000)).unwrap();
    idx.touch_events(&[eid(2)], ms(T + 7_200_000)).unwrap(); // heartbeat 2 h after the start
    assert_eq!(idx.recover_open_events(ms(T + 9_000_000)).unwrap(), 2);
    let one = idx.get_event(eid(1)).unwrap().unwrap();
    assert_eq!(
        (one.ended_at(), one.end_reason()),
        (Some(ms(T + 40_000)), Some(EndReason::Restart))
    );
    let two = idx.get_event(eid(2)).unwrap().unwrap();
    assert_eq!(
        two.ended_at(),
        Some(ms(T + 3_600_000)),
        "clamped to the longest event"
    );
    let three = idx.get_event(eid(3)).unwrap().unwrap();
    assert_eq!(
        three.end_reason(),
        Some(EndReason::Stopped),
        "a closed row is untouched"
    );
    assert_eq!(idx.recover_open_events(ms(T)).unwrap(), 0);
}

/// Statement size: 250 rows per statement, one transaction per statement, until one closes fewer.
#[test]
fn recover_open_runs_250_rows_per_transaction() {
    // (open rows, expected transactions): 0 none; 1 one; 249 one; 250 one (the next statement
    // closes nothing and rolls back); 251 two; 500 two; 501 three.
    for (n, txs) in [
        (0i64, 0i64),
        (1, 1),
        (249, 1),
        (250, 1),
        (251, 2),
        (500, 2),
        (501, 3),
    ] {
        let (_f, mut idx) = open_new();
        bulk(&idx, "cam1", T, 10, n, true);
        let g = generation(&idx);
        assert_eq!(
            idx.recover_open_events(ms(T)).unwrap(),
            u64::try_from(n).unwrap(),
            "{n}"
        );
        assert_eq!(generation(&idx) - g, txs, "{n} rows");
        let open_left: i64 = idx
            .conn
            .query_row(
                "SELECT count(*) FROM events WHERE ended_at_ms IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(open_left, 0);
    }
    assert_eq!(EVENT_BATCH_ROWS, 250);
}

// ---- sweep (W7) -------------------------------------------------------------------------------

#[test]
fn w7_the_sweep_closes_stale_open_rows_not_in_keep_as_abandoned() {
    let (_f, mut idx) = open_new();
    let now = T + 1_000_000;
    // Stale at the boundary: updated exactly at now - 90 s is NOT stale; one ms earlier is.
    for (id, upd) in [
        (1u64, now - SWEEP_STALE_MS - 1),
        (2, now - SWEEP_STALE_MS),
        (3, now - SWEEP_STALE_MS + 1),
        (4, now - SWEEP_STALE_MS - 1),
        (5, now - SWEEP_STALE_MS - 1),
    ] {
        idx.apply_event(&tr(open(id, "cam1", T))).unwrap();
        idx.touch_events(&[eid(id)], ms(upd)).unwrap();
    }
    idx.apply_event(&tr(closed(6, "cam1", T, T + 5))).unwrap();
    let swept = idx.sweep_orphan_events(&[eid(4)], ms(now)).unwrap();
    assert_eq!(swept, 2, "ids 1 and 5");
    for (id, reason) in [
        (1, Some(EndReason::Abandoned)),
        (5, Some(EndReason::Abandoned)),
        (2, None),
        (3, None),
        (4, None),
        (6, Some(EndReason::Stopped)),
    ] {
        assert_eq!(
            idx.get_event(eid(id)).unwrap().unwrap().end_reason(),
            reason,
            "{id}"
        );
    }
    // Closed at min(updated_at, start + 1 h).
    assert_eq!(
        idx.get_event(eid(1)).unwrap().unwrap().ended_at(),
        Some(ms(now - SWEEP_STALE_MS - 1))
    );
}

#[test]
fn the_sweep_clamps_the_end_to_an_hour_after_the_start() {
    let (_f, mut idx) = open_new();
    idx.apply_event(&tr(open(1, "cam1", T))).unwrap();
    idx.touch_events(&[eid(1)], ms(T + 7_200_000)).unwrap();
    assert_eq!(idx.sweep_orphan_events(&[], ms(T + 9_000_000)).unwrap(), 1);
    assert_eq!(
        idx.get_event(eid(1)).unwrap().unwrap().ended_at(),
        Some(ms(T + 3_600_000))
    );
}

#[test]
fn the_sweep_walks_every_batch_and_keeps_the_kept_rows_across_batches() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 600, true); // ids 1..=600, all stale at now
    let now = T + 10_000_000;
    // Keep a row in the first batch, one at the batch edge and one in the last.
    let keep = [eid(1), eid(250), eid(251), eid(600)];
    let g = generation(&idx);
    assert_eq!(idx.sweep_orphan_events(&keep, ms(now)).unwrap(), 596);
    // 600 candidates in batches of 250, 250, 100: three transactions.
    assert_eq!(generation(&idx) - g, 3);
    let open_ids = ids_of(
        &idx,
        "SELECT id FROM events WHERE ended_at_ms IS NULL ORDER BY id",
    );
    assert_eq!(open_ids, vec![1, 250, 251, 600]);
}

#[test]
fn the_sweep_moves_past_a_full_batch_of_kept_rows() {
    // 300 kept stale rows (more than one batch) in front of 5 that are not kept: the keyset must
    // advance past the kept ones, or the sweep would read the same 250 forever.
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 305, true);
    let keep: Vec<EventId> = (1..=300u64).map(eid).collect();
    assert_eq!(
        idx.sweep_orphan_events(&keep, ms(T + 10_000_000)).unwrap(),
        5
    );
    assert_eq!(open_count(&idx), 300);
}

#[test]
fn the_sweep_with_everything_kept_or_nothing_stale_writes_nothing() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 3, true);
    let g = generation(&idx);
    assert_eq!(
        idx.sweep_orphan_events(&[eid(1), eid(2), eid(3)], ms(T + 10_000_000))
            .unwrap(),
        0
    );
    assert_eq!(idx.sweep_orphan_events(&[], ms(T)).unwrap(), 0);
    assert_eq!(generation(&idx), g);
}

#[test]
fn the_sweep_keep_list_has_no_bound_and_a_kept_row_beyond_the_engine_size_survives() {
    // The ADR's keep is the open ids plus every queued id plus the in-flight ids: more than
    // MAX_ENGINE_KEYS is legitimate, and trimming it is the W7 race.
    let (_f, mut idx) = open_new();
    let n_rows = i64::try_from(MAX_ENGINE_KEYS).unwrap() + 100;
    bulk(&idx, "cam1", T, 10, n_rows, true);
    let keep: Vec<EventId> = (1..=u64::try_from(n_rows).unwrap()).map(eid).collect();
    assert_eq!(
        idx.sweep_orphan_events(&keep, ms(T + 10_000_000)).unwrap(),
        0
    );
    assert_eq!(open_count(&idx), n_rows);
    // Only the last row is left out of keep: it alone is swept.
    assert_eq!(
        idx.sweep_orphan_events(&keep[..keep.len() - 1], ms(T + 10_000_000))
            .unwrap(),
        1
    );
}

// ---- next_id ----------------------------------------------------------------------------------

#[test]
fn next_id_is_one_above_the_high_water_mark_even_after_rows_are_deleted() {
    let (_f, mut idx) = open_new();
    assert_eq!(idx.next_event_id().unwrap(), eid(1));
    idx.apply_event(&tr(closed(7, "cam1", T, T + 1))).unwrap();
    assert_eq!(idx.next_event_id().unwrap(), eid(8));
    idx.conn.execute("DELETE FROM events", []).unwrap();
    assert_eq!(
        idx.next_event_id().unwrap(),
        eid(8),
        "AUTOINCREMENT keeps the mark"
    );
    // A row inserted without an id takes it, and the seed moves on.
    bulk(&idx, "cam1", T, 10, 1, false);
    assert_eq!(ids_of(&idx, "SELECT id FROM events"), vec![8]);
    assert_eq!(idx.next_event_id().unwrap(), eid(9));
}

#[test]
fn next_id_refuses_a_mark_at_the_top_of_the_id_space() {
    let (_f, idx) = open_new();
    idx.conn
        .execute(
            "INSERT INTO sqlite_sequence (name, seq) VALUES ('events', ?1)",
            [i64::MAX - 1],
        )
        .unwrap();
    assert_eq!(
        idx.next_event_id().unwrap(),
        EventId::new(i64::MAX as u64).unwrap()
    );
    idx.conn
        .execute(
            "UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'events'",
            [i64::MAX],
        )
        .unwrap();
    let err = idx.next_event_id().unwrap_err();
    assert!(
        matches!(
            err,
            IndexError::CorruptRow {
                id: 0,
                field: "seq"
            }
        ),
        "{err:?}"
    );
}

// ---- event_counts -----------------------------------------------------------------------------

#[test]
fn opening_as_the_cli_does_leaves_a_drifted_event_counts_untouched() {
    let f = fixture();
    let idx = Index::open(&f.path).unwrap();
    bulk(&idx, "cam1", T, 10, 5, false);
    idx.conn
        .execute("UPDATE event_counts SET n = 99", [])
        .unwrap();
    drop(idx);
    let idx = Index::open(&f.path).unwrap();
    assert_eq!(counts(&idx), vec![("cam1".to_owned(), 99)]);
}

#[test]
fn the_repair_fixes_every_kind_of_drift_in_one_transaction_and_is_idempotent() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam-a", T, 10, 5, false);
    bulk(&idx, "cam-b", T, 10, 3, false);
    bulk(&idx, "cam-c", T, 10, 2, false);
    idx.conn
        .execute(
            "UPDATE event_counts SET n = 50 WHERE camera_id = 'cam-a'",
            [],
        )
        .unwrap(); // too high
    idx.conn
        .execute(
            "UPDATE event_counts SET n = 1 WHERE camera_id = 'cam-b'",
            [],
        )
        .unwrap(); // too low
    idx.conn
        .execute("DELETE FROM event_counts WHERE camera_id = 'cam-c'", [])
        .unwrap(); // missing
    idx.conn
        .execute("INSERT INTO event_counts VALUES ('cam-gone', 4)", [])
        .unwrap(); // no events
    let g = generation(&idx);
    assert_eq!(idx.repair_event_counts().unwrap(), CountRepair::Repaired(4));
    assert_eq!(generation(&idx) - g, 1, "one transaction");
    assert_eq!(counts(&idx), group_by(&idx));
    let g = generation(&idx);
    assert_eq!(idx.repair_event_counts().unwrap(), CountRepair::Unchanged);
    assert_eq!(generation(&idx), g, "an unchanged repair writes nothing");
}

#[test]
fn the_repair_on_a_busy_database_returns_busy_and_changes_nothing() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    bulk(&idx, "cam1", T, 10, 5, false);
    idx.conn
        .execute("UPDATE event_counts SET n = 99", [])
        .unwrap();
    idx.conn
        .busy_timeout(std::time::Duration::from_millis(1))
        .unwrap();
    // Another connection (the CLI, say) holds the write lock.
    let holder = raw(&f.path);
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(idx.repair_event_counts().unwrap(), CountRepair::Busy);
    holder.execute_batch("ROLLBACK").unwrap();
    assert_eq!(counts(&idx), vec![("cam1".to_owned(), 99)]);
    // Released: the next call repairs.
    assert_eq!(idx.repair_event_counts().unwrap(), CountRepair::Repaired(1));
}

#[test]
fn counts_equal_group_by_after_any_sequence_of_upserts_and_deletes() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};
    // Operations over a small id and camera space, so ids repeat and rows are updated, closed
    // twice, deleted and re-inserted.
    let op = (0u8..4, 1u64..8, 0usize..3);
    let mut runner = TestRunner::new(Config {
        cases: 40,
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(&proptest::collection::vec(op, 1..40), |ops| {
            let (_f, mut idx) = open_new();
            for (kind, id, c) in ops {
                let camera = ["cam-a", "cam-b", "cam-c"][c];
                match kind {
                    0 => idx.apply_event(&tr(open(id, camera, T + n(id)))).unwrap(),
                    1 => idx
                        .apply_event(&tr(closed(id, camera, T + n(id), T + n(id) + 5)))
                        .unwrap(),
                    2 => {
                        idx.conn
                            .execute("DELETE FROM events WHERE id = ?1", [n(id)])
                            .unwrap();
                    }
                    _ => {
                        idx.prune_events(&wardenlens_core::events::PrunePolicy::default(), ms(T))
                            .unwrap();
                        idx.conn
                            .execute("DELETE FROM events WHERE camera_id = ?1", [camera])
                            .unwrap();
                    }
                }
                prop_assert_eq!(counts(&idx), group_by(&idx));
            }
            Ok(())
        })
        .unwrap();
}
