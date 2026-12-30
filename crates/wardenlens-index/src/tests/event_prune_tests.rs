//! Event retention (ADR 0007 section 8 rules 1 to 3, W8, W9) and the query plans of the event
//! statements (invariant 6).

use wardenlens_core::events::{
    BACKSTOP_ROWS, EndReason, EventFilter, EventId, EventKind, EventLimit, PrunePolicy,
    PruneReport, backstop_cuts,
};
use wardenlens_core::storage::{SegmentIndex, Tier};

use super::event_tests::*;
use super::*;
use crate::{EVENT_BATCH_ROWS, STEP_READS, sql};

fn policy(cap: u32) -> PrunePolicy {
    PrunePolicy::new(cap).unwrap()
}

fn prune(idx: &mut Index, cap: u32) -> PruneReport {
    idx.prune_events(&policy(cap), ms(T)).unwrap()
}

fn open_ids(idx: &Index, camera: &str) -> Vec<i64> {
    let mut s = idx
        .conn
        .prepare("SELECT id FROM events WHERE camera_id = ?1 AND ended_at_ms IS NULL ORDER BY id")
        .unwrap();
    s.query_map([camera], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn all_ids(idx: &Index, camera: &str) -> Vec<i64> {
    let mut s = idx
        .conn
        .prepare("SELECT id FROM events WHERE camera_id = ?1 ORDER BY id")
        .unwrap();
    s.query_map([camera], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn seg(idx: &mut Index, camera: &str, start: i64) {
    idx.insert(&rec(camera, start, 1000, 5, 1), Tier::Hot)
        .unwrap();
}

// ---- rule 1: the recording rule ---------------------------------------------------------------

#[test]
fn rule_1_deletes_closed_events_that_ended_before_the_cameras_oldest_segment() {
    let (_f, mut idx) = open_new();
    let oldest = T + 1_000_000;
    seg(&mut idx, "cam1", oldest);
    seg(&mut idx, "cam1", oldest + 50_000_000); // a later segment does not matter
    seg(&mut idx, "cam3", T + 90_000_000); // another camera's segment does not matter
    // Ends at oldest - 1 (deleted), oldest (kept: not before), oldest + 1 (kept).
    idx.apply_event(&tr(closed(1, "cam1", oldest - 500, oldest - 1)))
        .unwrap();
    idx.apply_event(&tr(closed(2, "cam1", oldest - 500, oldest)))
        .unwrap();
    idx.apply_event(&tr(closed(3, "cam1", oldest - 500, oldest + 1)))
        .unwrap();
    // An open event older than the segment is never pruned, nor is a closed one without segments.
    idx.apply_event(&tr(open(4, "cam1", oldest - 900_000)))
        .unwrap();
    idx.apply_event(&tr(closed(5, "cam2", T, T + 5))).unwrap(); // cam2 has no segments
    idx.apply_event(&tr(closed(6, "cam3", T, T + 5))).unwrap(); // before cam3's oldest segment
    let r = prune(&mut idx, 20_000);
    assert_eq!((r.recording_rule, r.camera_cap, r.backstop), (2, 0, 0));
    assert_eq!(all_ids(&idx, "cam1"), [2, 3, 4]);
    assert_eq!(
        all_ids(&idx, "cam2"),
        [5],
        "a camera without segments is not wiped"
    );
    assert_eq!(all_ids(&idx, "cam3"), Vec::<i64>::new());
    assert_eq!(counts(&idx), group_by(&idx));
    // Idempotent: a second run has nothing to do.
    assert_eq!(prune(&mut idx, 20_000), PruneReport::default());
}

#[test]
fn rule_1_follows_the_oldest_segment_when_the_storage_tick_deletes_it() {
    let (_f, mut idx) = open_new();
    seg(&mut idx, "cam1", T + 100_000);
    let second = {
        seg(&mut idx, "cam1", T + 200_000);
        idx.latest_started_at(&cam("cam1")).unwrap().unwrap()
    };
    idx.apply_event(&tr(closed(1, "cam1", T + 100_500, T + 100_900)))
        .unwrap();
    assert_eq!(
        prune(&mut idx, 20_000).recording_rule,
        0,
        "inside the recorded span"
    );
    // The storage tick evicts the oldest segment: only now is the event history without a picture.
    idx.conn
        .execute(
            "DELETE FROM segments WHERE started_at_ms = ?1",
            [T + 100_000],
        )
        .unwrap();
    assert_eq!(second.as_i64(), T + 200_000);
    assert_eq!(prune(&mut idx, 20_000).recording_rule, 1);
}

// ---- statement size (every bulk delete is 250 rows per transaction) ---------------------------

#[test]
fn rule_1_deletes_250_rows_per_transaction() {
    // (rows, expected transactions): the statement that deletes fewer than 250 stops the loop; an
    // empty one rolls back and bumps nothing.
    for (rows, txs) in [
        (0i64, 0i64),
        (1, 1),
        (249, 1),
        (250, 1),
        (251, 2),
        (500, 2),
        (501, 3),
        (750, 3),
    ] {
        let (_f, mut idx) = open_new();
        seg(&mut idx, "cam1", T + 100_000_000);
        bulk(&idx, "cam1", T, 10, rows, false);
        let g = generation(&idx);
        let r = prune(&mut idx, 200_000);
        assert_eq!(r.recording_rule, u64::try_from(rows).unwrap(), "{rows}");
        assert_eq!(generation(&idx) - g, txs, "{rows} rows");
        assert_eq!(n_rows(&idx), 0);
    }
    assert_eq!(EVENT_BATCH_ROWS, 250);
}

#[test]
fn rule_2_deletes_250_rows_per_transaction_and_exactly_the_quota() {
    // (quota, expected transactions): the last statement's LIMIT is what is left of the quota.
    for (quota, txs) in [
        (1i64, 1i64),
        (249, 1),
        (250, 1),
        (251, 2),
        (500, 2),
        (501, 3),
    ] {
        let (_f, mut idx) = open_new();
        bulk(&idx, "cam1", T, 10, 100 + quota, false);
        let g = generation(&idx);
        let r = prune(&mut idx, 100);
        assert_eq!(r.camera_cap, u64::try_from(quota).unwrap(), "{quota}");
        assert_eq!(generation(&idx) - g, txs, "quota {quota}");
        assert_eq!(n_rows(&idx), 100);
    }
}

#[test]
fn rule_1_deletions_count_against_the_cap_so_one_run_never_over_deletes() {
    let (_f, mut idx) = open_new();
    seg(&mut idx, "cam1", T + 100_000_000);
    bulk(&idx, "cam1", T, 10, 60, false); // 60 old rows: rule 1 takes them
    bulk(&idx, "cam1", T + 200_000_000, 10, 90, false); // 90 newer rows
    // n = 150 at the read; after rule 1 it is 90, under the cap of 100: rule 2 takes nothing.
    let r = prune(&mut idx, 100);
    assert_eq!((r.recording_rule, r.camera_cap, r.backstop), (60, 0, 0));
    assert_eq!(n_rows(&idx), 90);
}

// ---- rule 2: the per-camera row cap -----------------------------------------------------------

#[test]
fn rule_2_keeps_the_newest_rows_by_start_then_id_and_the_cap_is_exact() {
    for (rows, deleted) in [(99i64, 0u64), (100, 0), (101, 1), (102, 2)] {
        let (_f, mut idx) = open_new();
        bulk(&idx, "cam1", T, 10, rows, false);
        let r = prune(&mut idx, 100);
        assert_eq!(
            (r.recording_rule, r.camera_cap, r.backstop),
            (0, deleted, 0),
            "{rows}"
        );
        // The survivors are the newest `min(rows, 100)` ids.
        let kept = all_ids(&idx, "cam1");
        let first = rows - i64::min(rows, 100) + 1;
        assert_eq!(kept, (first..=rows).collect::<Vec<_>>(), "{rows}");
        assert_eq!(counts(&idx), group_by(&idx));
    }
}

#[test]
fn rule_2_breaks_ties_in_start_time_by_id() {
    let (_f, mut idx) = open_new();
    for id in 1..=105u64 {
        idx.apply_event(&tr(closed(id, "cam1", T, T + 5))).unwrap(); // all start together
    }
    assert_eq!(prune(&mut idx, 100).camera_cap, 5);
    assert_eq!(
        all_ids(&idx, "cam1"),
        (6..=105).collect::<Vec<_>>(),
        "lowest ids go first"
    );
}

#[test]
fn w8_a_flooding_camera_pays_for_itself_and_a_quiet_one_keeps_everything() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam-x", T, 10, 500, false);
    bulk(&idx, "cam-y", T, 10, 5, false);
    let r = prune(&mut idx, 100);
    assert_eq!(r.camera_cap, 400);
    assert_eq!(
        all_ids(&idx, "cam-x"),
        (401..=500).collect::<Vec<_>>(),
        "its newest 100"
    );
    assert_eq!(all_ids(&idx, "cam-y").len(), 5);
    assert_eq!(counts(&idx), group_by(&idx));
}

#[test]
fn an_open_event_is_never_pruned_and_a_camera_that_cannot_meet_its_quota_stops() {
    let (_f, mut idx) = open_new();
    // 300 open rows, cap 100: quota 200, nothing closed to take.
    bulk(&idx, "cam-open", T, 10, 300, true);
    let g = generation(&idx);
    let r = prune(&mut idx, 100);
    assert_eq!((r.camera_cap, r.recording_rule, r.backstop), (0, 0, 0));
    assert_eq!(open_ids(&idx, "cam-open").len(), 300);
    assert_eq!(generation(&idx), g, "no write at all");
    // 10 closed + 300 open: quota 210, only the 10 closed rows go, then the loop stops.
    bulk(&idx, "cam-mixed", T, 10, 10, false);
    bulk(&idx, "cam-mixed", T + 1_000_000, 10, 300, true);
    let r = prune(&mut idx, 100);
    assert_eq!(r.camera_cap, 10);
    assert_eq!(all_ids(&idx, "cam-mixed").len(), 300);
    assert_eq!(open_ids(&idx, "cam-mixed").len(), 300);
}

#[test]
fn old_open_rows_do_not_shield_newer_closed_ones_from_the_cap_order() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 60, true); // ids 1..=60, oldest, open
    bulk(&idx, "cam1", T + 10_000, 10, 90, false); // ids 61..=150, closed
    let r = prune(&mut idx, 100);
    assert_eq!(r.camera_cap, 50, "n 150 - cap 100");
    assert_eq!(open_ids(&idx, "cam1").len(), 60);
    assert_eq!(all_ids(&idx, "cam1").len(), 100);
    assert_eq!(
        all_ids(&idx, "cam1")[60],
        111,
        "the 50 oldest closed rows went"
    );
}

// ---- rule 3: the global backstop (W9) ---------------------------------------------------------

#[test]
fn rule_3_lowers_the_largest_cameras_first_oldest_rows_first() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam-a", T, 10, 300, false);
    bulk(&idx, "cam-b", T, 10, 100, false);
    bulk(&idx, "cam-c", T, 10, 50, false);
    let r = idx.prune_with_backstop(policy(1000), 300).unwrap().report;
    assert_eq!((r.recording_rule, r.camera_cap, r.backstop), (0, 0, 150));
    assert_eq!(all_ids(&idx, "cam-a").len(), 150);
    assert_eq!(all_ids(&idx, "cam-b").len(), 100);
    assert_eq!(all_ids(&idx, "cam-c").len(), 50);
    assert_eq!(all_ids(&idx, "cam-a")[0], 151, "its oldest rows went");
    assert_eq!(counts(&idx), group_by(&idx));
}

#[test]
fn rules_2_and_3_share_one_read_of_the_counts() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam-a", T, 10, 500, false);
    bulk(&idx, "cam-b", T, 10, 300, false);
    // Cap 300 takes 200 from cam-a; then 300 + 300 = 600 against a backstop of 500 takes 50 each.
    let r = idx.prune_with_backstop(policy(300), 500).unwrap().report;
    assert_eq!((r.camera_cap, r.backstop), (200, 100));
    assert_eq!(all_ids(&idx, "cam-a").len(), 250);
    assert_eq!(all_ids(&idx, "cam-b").len(), 250);
}

#[test]
fn rule_3_never_takes_an_open_row_and_a_total_at_the_limit_takes_nothing() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam-a", T, 10, 200, true);
    bulk(&idx, "cam-b", T, 10, 100, false);
    assert_eq!(
        idx.prune_with_backstop(policy(1000), 300).unwrap().report,
        PruneReport::default()
    );
    // One over: the largest (all open, nothing to give) is cut, so nothing goes at all.
    bulk(&idx, "cam-b", T + 5_000_000, 10, 1, false);
    let r = idx.prune_with_backstop(policy(1000), 300).unwrap().report;
    assert_eq!(r.backstop, 0, "cam-a's quota is open rows only");
    assert_eq!(open_ids(&idx, "cam-a").len(), 200);
}

/// W9, scaled: 1,024 cameras, one far larger than the rest, a backstop below the total.
#[test]
fn w9_one_run_lowers_the_largest_first_and_every_camera_ends_at_its_planned_level() {
    let (_f, mut idx) = open_new();
    let cameras: Vec<String> = (0..1024).map(|i| format!("cam-{i:04}")).collect();
    let mut sizes = Vec::new();
    for (i, c) in cameras.iter().enumerate() {
        let n = match i {
            0 => 3000,
            1 | 2 => 1200,
            _ => 7 + i64::try_from(i % 5).unwrap(),
        };
        bulk(&idx, c, T, 10, n, false);
        sizes.push(u64::try_from(n).unwrap());
    }
    let total: u64 = sizes.iter().sum();
    let backstop = total - 2_000;
    let g = generation(&idx);
    let r = idx
        .prune_with_backstop(policy(200_000), backstop)
        .unwrap()
        .report;
    assert_eq!(r.backstop, 2_000);
    assert_eq!(r.camera_cap + r.recording_rule, 0);
    // Every camera ends at the level the plan gave it; the small ones are untouched.
    let plan = backstop_cuts(&sizes, backstop);
    let mut txs = 0;
    for (c, (size, cut)) in cameras.iter().zip(sizes.iter().zip(&plan)) {
        assert_eq!(all_ids(&idx, c).len() as u64, size - cut, "{c}");
        txs += cut.div_ceil(250);
    }
    assert!(
        plan[3..].iter().all(|c| *c == 0),
        "only the three largest give rows up"
    );
    assert_eq!(
        i64::try_from(txs).unwrap(),
        generation(&idx) - g,
        "250 rows per statement"
    );
    assert!(n_rows(&idx) <= n(backstop));
    assert_eq!(counts(&idx), group_by(&idx));
}

/// W9 at full size: 1,050,000 rows over 1,024 cameras, one with 20,000. Slow (about 25 s in a
/// debug build), so it runs on request: `cargo test -p wardenlens-index -- --ignored w9_full`.
#[test]
#[ignore = "full-size W9: about a million rows; run on request"]
fn w9_full_size_run() {
    let (_f, mut idx) = open_new();
    for i in 0..1024 {
        let n = if i == 0 { 20_000 } else { 1_005 };
        bulk(&idx, &format!("cam-{i:04}"), T, 10, n, false);
    }
    let total = n_rows(&idx);
    assert_eq!(total, 20_000 + 1023 * 1_005);
    let r = idx.prune_events(&policy(20_000), ms(T)).unwrap();
    assert_eq!(n_rows(&idx), n(BACKSTOP_ROWS));
    assert_eq!(n(r.backstop), total - n(BACKSTOP_ROWS));
    assert_eq!(counts(&idx), group_by(&idx));
}

// ---- plans (invariant 6) ----------------------------------------------------------------------

fn plan(
    idx: &Index,
    stmt: impl Into<crate::sql::ReadSql>,
    args: &[&dyn rusqlite::ToSql],
) -> Vec<String> {
    let mut s = idx
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {}", stmt.into().text()))
        .unwrap();
    s.query_map(args, |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn populated() -> (Fixture, Index) {
    let (f, idx) = open_new();
    for c in ["cam1", "cam2", "cam3"] {
        bulk(&idx, c, T, 10_000, 30, false);
    }
    bulk(&idx, "cam1", T + 5_000_000, 10_000, 3, true);
    (f, idx)
}

/// No statement may scan the events table without an index.
fn no_table_scan(p: &[String]) {
    for line in p {
        assert!(
            !line.starts_with("SCAN events") || line.contains("INDEX"),
            "full table scan: {p:?}"
        );
    }
}

#[test]
fn the_list_by_camera_and_time_searches_the_camera_start_index() {
    let (_f, idx) = populated();
    let p = plan(
        &idx,
        sql::LIST_EVENTS_CAMERA,
        &[
            &"cam1", &0_i64, &1_i64, &2_i64, &3_i64, &4_i64, &5_i64, &6_i64, &0_i64,
        ],
    );
    // The closed rows: a range of events_camera_start on the camera and the start time.
    assert!(
        p.iter().any(
            |l| l.starts_with("SEARCH events USING INDEX events_camera_start")
                && l.contains("camera_id=?")
                && l.contains("started_at_ms>?")
                && l.contains("started_at_ms<?")
        ),
        "{p:?}"
    );
    // The open rows: the partial index, never the camera's whole history.
    assert!(
        p.iter()
            .any(|l| l.starts_with("SEARCH events USING INDEX events_open")
                && l.contains("camera_id=?")),
        "{p:?}"
    );
    assert!(
        !p.iter()
            .any(|l| l.contains("events_camera_start (camera_id=?)")),
        "{p:?}"
    );
    no_table_scan(&p);
}

#[test]
fn the_list_over_every_camera_uses_the_start_index_and_the_partial_open_index() {
    let (_f, idx) = populated();
    let p = plan(
        &idx,
        sql::LIST_EVENTS_ALL,
        &[
            &0_i64, &1_i64, &2_i64, &3_i64, &4_i64, &5_i64, &6_i64, &0_i64,
        ],
    );
    assert!(
        p.iter()
            .any(|l| l.starts_with("SEARCH events USING INDEX events_start")
                && l.contains("started_at_ms>?")
                && l.contains("started_at_ms<?")),
        "{p:?}"
    );
    assert!(p.iter().any(|l| l.contains("events_open")), "{p:?}");
    no_table_scan(&p);
}

#[test]
fn the_retention_statements_walk_the_camera_start_index() {
    let (_f, idx) = populated();
    for (stmt, args) in [
        (
            sql::PRUNE_BEFORE_SEGMENT,
            vec![&"cam1" as &dyn rusqlite::ToSql, &250_i64],
        ),
        (sql::PRUNE_OLDEST_CLOSED, vec![&"cam1", &250_i64]),
    ] {
        let p = plan(&idx, stmt, &args);
        assert!(
            p.iter().any(
                |l| l.starts_with("SEARCH events USING INDEX events_camera_start (camera_id=?")
            ),
            "{stmt}: {p:?}"
        );
        no_table_scan(&p);
    }
    let p = plan(&idx, sql::EVENT_COUNTS, &[&100_i64, &""]);
    assert!(
        p.iter().all(|l| !l.contains("events ")),
        "the counts are read from event_counts: {p:?}"
    );
    let p = plan(&idx, sql::STALE_OPEN_EVENTS, &[&1_i64, &2_i64, &3_i64]);
    no_table_scan(&p);
    let p = plan(&idx, sql::EVENT_SEQUENCE, &[]);
    assert!(p.iter().all(|l| l.contains("sqlite_sequence")), "{p:?}");
}

/// The measured fact behind the shape: at many rows the list reads a handful of them. Counting
/// rows read is not available through the driver, so the plan above is the contract; this checks
/// the answer at a scale where a full-camera scan would be visible in the plan and stays correct.
#[test]
fn a_busy_cameras_list_is_correct_at_scale() {
    let (_f, idx) = open_new();
    bulk(&idx, "cam1", T, 10_000, 5000, false);
    let f = EventFilter::new(
        Some(cam("cam1")),
        &[EventKind::Motion],
        Some(ms(T + 49_000_000)),
        None,
    )
    .unwrap();
    let page = idx
        .list_events(&f, EventLimit::new(1000).unwrap(), None)
        .unwrap();
    // Events end 1 s after they start, so the rows from step 4900 on overlap `from`.
    assert_eq!(page.items.len(), 100);
    assert!(
        page.items
            .iter()
            .all(|e| e.end_reason() == Some(EndReason::Stopped))
    );
}

// ---- the plan of every events statement (PERF-1) ----------------------------------------------

/// Every events statement, with the index its plan must name and the plan text it must never have.
/// Production never runs ANALYZE, so the planner's choice is not left to statistics.
#[test]
fn every_events_statement_names_its_index_and_never_walks_the_primary_key_range() {
    let (_f, idx) = populated();
    let t: &dyn rusqlite::ToSql = &"cam1";
    let i: &dyn rusqlite::ToSql = &1_i64;
    let table: Vec<(&str, sql::ReadSql, Vec<&dyn rusqlite::ToSql>, &str)> = vec![
        (
            "STALE_OPEN_EVENTS",
            sql::STALE_OPEN_EVENTS,
            vec![i, i, i],
            "events_open",
        ),
        (
            "CLOSE_OPEN_EVENTS",
            sql::CLOSE_OPEN_EVENTS.into(),
            vec![i, i],
            "events_open",
        ),
        (
            "CLOSE_STALE_EVENT",
            sql::CLOSE_STALE_EVENT.into(),
            vec![i, i, i],
            "INTEGER PRIMARY KEY (rowid=?)",
        ),
        (
            "TOUCH_EVENT",
            sql::TOUCH_EVENT.into(),
            vec![i, i],
            "INTEGER PRIMARY KEY (rowid=?)",
        ),
        (
            "GET_EVENT",
            sql::GET_EVENT,
            vec![i],
            "INTEGER PRIMARY KEY (rowid=?)",
        ),
        (
            "LIST_EVENTS_CAMERA",
            sql::LIST_EVENTS_CAMERA,
            vec![t, i, i, i, i, i, i, i, i],
            "events_camera_start",
        ),
        (
            "LIST_EVENTS_ALL",
            sql::LIST_EVENTS_ALL,
            vec![i, i, i, i, i, i, i, i],
            "events_start",
        ),
        (
            "LIST_FILTERED_CAMERA",
            sql::LIST_FILTERED_CAMERA,
            vec![t, i, i, i, i, i, i],
            "INDEX events_filtered (camera_id=? AND started_at_ms<?)",
        ),
        (
            "LIST_FILTERED_ALL",
            sql::LIST_FILTERED_ALL,
            vec![i, i, i, i, i, i],
            "events_filtered",
        ),
        (
            "LATE_VERDICT",
            sql::LATE_VERDICT.into(),
            vec![i, i, i],
            "INTEGER PRIMARY KEY (rowid=?)",
        ),
        (
            "EXCESS_FILTERED",
            sql::EXCESS_FILTERED,
            vec![t],
            "events_filtered (camera_id=?)",
        ),
        (
            "PRUNE_FILTERED",
            sql::PRUNE_FILTERED.into(),
            vec![t, i],
            "events_filtered (camera_id=?)",
        ),
        (
            "NEWEST_STORED_TIME",
            sql::NEWEST_STORED_TIME,
            vec![i],
            "events_filtered",
        ),
        (
            "NEWEST_STORED_TIME (segments)",
            sql::NEWEST_STORED_TIME,
            vec![i],
            "INDEX segments_tier_end (tier=? AND ended_at_ms<?)",
        ),
        (
            "EVENT_RECOVERY",
            sql::EVENT_RECOVERY,
            vec![],
            "INTEGER PRIMARY KEY (rowid=?)",
        ),
        (
            "ANY_UNWATCHED (pending)",
            sql::ANY_UNWATCHED,
            vec![i, i],
            "events_pending",
        ),
        (
            "ANY_UNWATCHED (filtered)",
            sql::ANY_UNWATCHED,
            vec![i, i],
            "events_filtered",
        ),
        (
            "RESET_UNWATCHED (pending)",
            sql::RESET_UNWATCHED.into(),
            vec![i, i, i],
            "events_pending",
        ),
        (
            "RESET_UNWATCHED (filtered)",
            sql::RESET_UNWATCHED.into(),
            vec![i, i, i],
            "events_filtered",
        ),
        (
            "PRUNE_BEFORE_SEGMENT",
            sql::PRUNE_BEFORE_SEGMENT.into(),
            vec![t, i],
            "events_camera_start",
        ),
        (
            "PRUNE_OLDEST_CLOSED",
            sql::PRUNE_OLDEST_CLOSED.into(),
            vec![t, i],
            "events_camera_start",
        ),
        (
            "EVENTS_BEFORE_SEGMENT",
            sql::EVENTS_BEFORE_SEGMENT,
            vec![t],
            "segments_camera_start",
        ),
        (
            "EVENTS_BEFORE_SEGMENT (events)",
            sql::EVENTS_BEFORE_SEGMENT,
            vec![t],
            "events_camera_start",
        ),
        (
            "PRUNE_BEFORE_SEGMENT (segments)",
            sql::PRUNE_BEFORE_SEGMENT.into(),
            vec![t, i],
            "segments_camera_start",
        ),
        ("ANY_OPEN_EVENT", sql::ANY_OPEN_EVENT, vec![], "events_open"),
        (
            "LIVE_EVENT_COUNT",
            sql::LIVE_EVENT_COUNT,
            vec![t],
            "PRIMARY KEY (camera_id=?)",
        ),
        (
            "EVENT_COUNTS",
            sql::EVENT_COUNTS,
            vec![i, t],
            "event_counts",
        ),
    ];
    for (name, stmt, args, index) in table {
        let p = plan(&idx, stmt, &args);
        assert!(
            p.iter().any(|l| l.contains(index)),
            "{name} must name {index}: {p:?}"
        );
        no_table_scan(&p);
    }
    // The sweep's candidate read specifically: the walk of the primary-key range is what it must
    // never be (56 ms at a million rows on every sweep), and `no_table_scan` cannot see it.
    let p = plan(&idx, sql::STALE_OPEN_EVENTS, &[i, i, i]);
    assert!(
        !p.iter()
            .any(|l| l.contains("INTEGER PRIMARY KEY (rowid>?)")),
        "{p:?}"
    );
}

// ---- the step API (one statement, one transaction, one lock acquisition) ------------------------

fn mixed() -> (Fixture, Index) {
    let (f, mut idx) = open_new();
    seg(&mut idx, "cam-a", T + 100_000_000);
    bulk(&idx, "cam-a", T, 10, 300, false); // rule 1 takes these (ended before the segment)
    bulk(&idx, "cam-a", T + 200_000_000, 10, 450, false);
    bulk(&idx, "cam-b", T, 10, 700, false);
    bulk(&idx, "cam-c", T, 10, 120, false);
    (f, idx)
}

fn remaining(idx: &Index) -> Vec<(i64, i64)> {
    let mut s = idx
        .conn
        .prepare("SELECT id, ended_at_ms IS NULL FROM events ORDER BY id")
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn a_step_is_exactly_one_write_transaction_of_at_most_250_rows() {
    let (_f, mut idx) = mixed();
    let mut plan = idx.prune_plan(&policy(300)).unwrap();
    let mut steps = 0;
    loop {
        let g = generation(&idx);
        let Some(r) = idx.prune_step(&mut plan).unwrap() else {
            assert_eq!(generation(&idx), g, "the final step writes nothing");
            break;
        };
        let d = r.recording_rule + r.camera_cap + r.backstop;
        assert!(d > 0 && d <= 250, "{r:?}");
        assert_eq!(generation(&idx) - g, 1, "step {steps}: one transaction");
        assert_eq!(
            [r.recording_rule, r.camera_cap, r.backstop]
                .iter()
                .filter(|x| **x > 0)
                .count(),
            1
        );
        steps += 1;
    }
    // rule 1: 300 (250 + 50); cap 300: cam-a 450 -> 150 (one), cam-b 700 -> 400 (250 + 150).
    assert_eq!(steps, 2 + 1 + 2);
    assert!(
        idx.prune_step(&mut plan).unwrap().is_none(),
        "done stays done"
    );
}

#[test]
fn running_the_steps_to_the_end_equals_the_whole_run() {
    for (cap, backstop) in [
        (300u32, 1_000_000u64),
        (300, 900),
        (100, 400),
        (20_000, 500),
    ] {
        let (_f1, mut whole) = mixed();
        let (_f2, mut stepped) = mixed();
        let want = whole.prune_with_backstop(policy(cap), backstop).unwrap();
        let mut plan = stepped
            .prune_plan_with_backstop(policy(cap), backstop)
            .unwrap();
        let mut got = PruneReport::default();
        while let Some(r) = stepped.prune_step(&mut plan).unwrap() {
            got.recording_rule += r.recording_rule;
            got.camera_cap += r.camera_cap;
            got.backstop += r.backstop;
        }
        assert_eq!(got, want.report, "cap {cap} backstop {backstop}");
        assert_eq!(remaining(&whole), remaining(&stepped));
        assert_eq!(counts(&stepped), group_by(&stepped));
    }
}

#[test]
fn a_plan_survives_inserts_between_steps_and_never_deletes_more_than_its_quota() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 700, false); // cap 100: quota 600 (250, 250, 100)
    let mut plan = idx.prune_plan(&policy(100)).unwrap();
    let first = idx.prune_step(&mut plan).unwrap().unwrap();
    assert_eq!(first.camera_cap, 250);
    // The recorder and the writer keep going between steps: 400 newer rows and one open row.
    bulk(&idx, "cam1", T + 500_000_000, 10, 400, false);
    idx.apply_event(&tr(open(9_999, "cam1", T + 900_000_000)))
        .unwrap();
    let mut deleted = first.camera_cap;
    while let Some(r) = idx.prune_step(&mut plan).unwrap() {
        deleted += r.camera_cap;
    }
    assert_eq!(
        deleted, 600,
        "exactly the quota of the counts read at the plan"
    );
    assert_eq!(n_rows(&idx), 700 + 400 + 1 - 600);
    // The rows that went are the oldest 600 originals; the new ones all remain.
    let ids = all_ids(&idx, "cam1");
    assert_eq!(ids[0], 601);
    assert!(ids.contains(&9_999));
    assert_eq!(counts(&idx), group_by(&idx));
}

#[test]
fn a_camera_whose_rows_vanish_between_steps_is_never_cut_below_its_cap() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 700, false);
    let mut plan = idx.prune_plan(&policy(100)).unwrap();
    idx.prune_step(&mut plan).unwrap().unwrap();
    // Another process deletes most of the camera (all but 40 rows), so the next statement is short.
    idx.conn
        .execute("DELETE FROM events WHERE id > 290 AND id <= 700", [])
        .unwrap();
    let mut rest = 0;
    while let Some(r) = idx.prune_step(&mut plan).unwrap() {
        rest += r.camera_cap;
    }
    // 40 rows left is below the cap of 100: the live count is the floor, nothing more goes.
    assert_eq!(rest, 0);
    assert_eq!(n_rows(&idx), 40);
}

#[test]
fn the_sweep_steps_are_one_transaction_each_and_recheck_staleness() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 300, true);
    let now = T + 10_000_000;
    let keep = [eid(1)];
    let mut plan = Index::sweep_plan(&keep, ms(now));
    let g = generation(&idx);
    assert_eq!(
        idx.sweep_step(&mut plan).unwrap(),
        Some(249),
        "250 candidates, 1 kept"
    );
    assert_eq!(generation(&idx) - g, 1);
    // Between steps the writer heartbeats a row of the next batch: it is no longer stale.
    idx.touch_events(&[eid(260)], ms(now)).unwrap();
    let g = generation(&idx);
    assert_eq!(
        idx.sweep_step(&mut plan).unwrap(),
        Some(49),
        "50 candidates, 1 now fresh"
    );
    assert_eq!(generation(&idx) - g, 1);
    assert_eq!(idx.sweep_step(&mut plan).unwrap(), None);
    assert_eq!(idx.sweep_step(&mut plan).unwrap(), None);
    assert_eq!(open_ids(&idx, "cam1"), [1, 260]);
}

#[test]
fn a_sweep_step_over_only_kept_rows_writes_nothing() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 3, true);
    let keep = [eid(1), eid(2), eid(3)];
    let mut plan = Index::sweep_plan(&keep, ms(T + 10_000_000));
    let g = generation(&idx);
    assert_eq!(idx.sweep_step(&mut plan).unwrap(), Some(0));
    assert_eq!(generation(&idx), g);
}

#[test]
fn recovery_steps_close_250_rows_in_one_transaction_each() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 600, true);
    for (want, txs) in [(250u64, 1i64), (250, 1), (100, 1), (0, 0)] {
        let g = generation(&idx);
        assert_eq!(idx.recover_open_step().unwrap(), want);
        assert_eq!(generation(&idx) - g, txs);
    }
}

// ---- the counts read -----------------------------------------------------------------------------

#[test]
fn the_counts_read_skips_empty_cameras() {
    let (_f, idx) = open_new();
    idx.conn
        .execute(
            "INSERT INTO event_counts VALUES ('gone', 0), ('here', 3)",
            [],
        )
        .unwrap();
    assert_eq!(
        idx.event_counts("").unwrap().0,
        vec![("here".to_owned(), 3)]
    );
    assert_eq!(idx.event_counts("here").unwrap().0, vec![]);
}

/// More cameras than one read holds: the run says so, and the next run resumes after the last
/// camera read, so the camera past the limit is pruned by it (and the run after starts over).
#[test]
fn a_truncated_read_is_reported_and_the_next_run_resumes_after_it() {
    use crate::events::MAX_COUNT_ROWS;
    let (_f, mut idx) = open_new();
    let fill = |idx: &Index, n: usize| {
        idx.conn.execute("DELETE FROM event_counts", []).unwrap();
        idx.conn
            .execute(
                "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < ?1) \
                 INSERT INTO event_counts SELECT 'c' || i, 1 FROM s",
                [i64::try_from(n).unwrap()],
            )
            .unwrap();
    };
    // Exactly the limit: not truncated.
    fill(&idx, MAX_COUNT_ROWS);
    assert!(
        !idx.prune_events_run(&policy(100), ms(T))
            .unwrap()
            .counts_truncated
    );
    // One camera more (the last by id, with real rows over its cap): truncated, and said so.
    fill(&idx, MAX_COUNT_ROWS + 5);
    bulk(&idx, "zlast", T, 10, 300, false);
    let run = idx.prune_events_run(&policy(100), ms(T)).unwrap();
    assert!(run.counts_truncated);
    assert_eq!(
        run.report,
        PruneReport::default(),
        "zlast was past the limit"
    );
    assert_eq!(all_ids(&idx, "zlast").len(), 300);
    // The next run starts after the last camera read, reaches it and is not truncated.
    let run = idx.prune_events_run(&policy(100), ms(T)).unwrap();
    assert!(!run.counts_truncated);
    assert_eq!(run.report.camera_cap, 200);
    assert_eq!(all_ids(&idx, "zlast").len(), 100);
    // And the one after starts over from the first camera.
    let plan = idx.prune_plan(&policy(100)).unwrap();
    assert!(plan.counts_truncated());
}

// ---- what a step begins, counted at the driver (rolled-back transactions included) ---------------

use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::sync::{Arc, Mutex};

/// Every top-level statement the connection starts from now on, in order (trigger bodies, which the
/// driver reports as `-- ...` comments, are left out).
pub(super) fn trace(idx: &mut Index) -> Arc<Mutex<Vec<String>>> {
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    idx.conn
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |e: TraceEvent<'_>| {
                if let TraceEvent::Stmt(_, text) = e
                    && !text.starts_with("--")
                {
                    sink.lock().unwrap().push(text.to_owned());
                }
            }),
        )
        .unwrap();
    log
}

/// (transactions begun, rollbacks, statements) since the last call.
pub(super) fn drain_log(log: &Arc<Mutex<Vec<String>>>) -> (usize, usize, usize) {
    let v = std::mem::take(&mut *log.lock().unwrap());
    let begins = v.iter().filter(|t| t.starts_with("BEGIN")).count();
    let rollbacks = v.iter().filter(|t| t.starts_with("ROLLBACK")).count();
    (begins, rollbacks, v.len())
}

#[test]
fn the_tracer_sees_begin_rollback_and_commit() {
    // The counting below is only worth something if the tracer really reports them.
    let (_f, mut idx) = open_new();
    let log = trace(&mut idx);
    idx.apply_event(&tr(open(1, "c", T))).unwrap();
    let (begins, rollbacks, _) = drain_log(&log);
    assert_eq!((begins, rollbacks), (1, 0));
    // A recovery of nothing used to begin and roll back; the guard makes it a read.
    idx.recover_open_step().unwrap();
    idx.recover_open_step().unwrap();
    let (begins, rollbacks, stmts) = drain_log(&log);
    assert_eq!(
        (begins, rollbacks, stmts),
        (1, 0, 6),
        "read, begin, close, bump, commit, read"
    );
    idx.touch_events(&[], ms(T)).unwrap();
    // A write that finds nothing, through the raw helper, is a begin and a rollback.
    idx.delete_batch(sql::PRUNE_OLDEST_CLOSED, "nobody", 5)
        .unwrap();
    let (begins, rollbacks, _) = drain_log(&log);
    assert_eq!((begins, rollbacks), (1, 1));
}

/// 300 cameras with nothing to prune (half of them with segments that cover their events): no call
/// begins a transaction, none is rolled back, and a call is bounded by the read budget.
#[test]
fn a_prune_step_over_many_cameras_with_nothing_to_prune_begins_no_transaction() {
    let (_f, mut idx) = open_new();
    for i in 0..300 {
        let c = format!("cam-{i:03}");
        bulk(&idx, &c, T + 1_000_000, 10, 5, false);
        if i % 2 == 0 {
            seg(&mut idx, &c, T); // the segment starts before the events: rule 1 has nothing
        }
    }
    let log = trace(&mut idx);
    let mut plan = idx.prune_plan(&policy(100)).unwrap();
    drain_log(&log);
    let mut calls = 0;
    while let Some(r) = idx.prune_step(&mut plan).unwrap() {
        calls += 1;
        assert_eq!(r, PruneReport::default());
        let (begins, rollbacks, stmts) = drain_log(&log);
        assert_eq!((begins, rollbacks), (0, 0), "call {calls}");
        assert!(stmts <= STEP_READS, "call {calls}: {stmts} statements");
        assert!(calls < 100);
    }
    // 300 cameras at up to 64 per call: at least 5 calls, each bounded; the final one says done.
    assert!(calls >= 300 / STEP_READS, "{calls}");
    assert_eq!(n_rows(&idx), 1500);
}

/// Over cameras that do have rows to delete: a call begins at most one transaction and none is
/// rolled back; the read guard stands in front of every delete.
#[test]
fn a_prune_step_begins_at_most_one_transaction_and_rolls_none_back() {
    let (_f, mut idx) = open_new();
    for i in 0..40 {
        let c = format!("cam-{i:03}");
        if i % 4 == 0 {
            seg(&mut idx, &c, T + 100_000_000);
            bulk(&idx, &c, T, 10, 300, false); // rule 1: all of them
        } else if i % 4 == 1 {
            bulk(&idx, &c, T, 10, 130, false); // over the cap of 100
        } else {
            bulk(&idx, &c, T, 10, 20, false); // nothing
        }
    }
    let log = trace(&mut idx);
    let mut plan = idx
        .prune_plan_with_backstop(policy(100), 1_000_000)
        .unwrap();
    drain_log(&log);
    let (mut writes, mut calls) = (0, 0);
    while let Some(r) = idx.prune_step(&mut plan).unwrap() {
        calls += 1;
        let (begins, rollbacks, stmts) = drain_log(&log);
        assert!(
            begins <= 1 && rollbacks == 0,
            "call {calls}: {begins} {rollbacks}"
        );
        assert!(stmts <= STEP_READS + 2, "call {calls}: {stmts}");
        let deleted = r.recording_rule + r.camera_cap + r.backstop;
        assert_eq!(
            begins == 1,
            deleted > 0,
            "call {calls}: a transaction iff rows went"
        );
        writes += begins;
    }
    // 10 cameras x (250 + 50) + 10 cameras x 30.
    assert_eq!(writes, 10 * 2 + 10);
}

#[test]
fn sweep_and_recovery_steps_begin_a_transaction_only_to_close_rows() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 300, true);
    let log = trace(&mut idx);
    let now = T + 10_000_000;
    // Every stale row kept: candidate reads only.
    let keep: Vec<EventId> = (1..=300u64).map(eid).collect();
    let mut plan = Index::sweep_plan(&keep, ms(now));
    while idx.sweep_step(&mut plan).unwrap().is_some() {
        let (begins, rollbacks, stmts) = drain_log(&log);
        assert_eq!((begins, rollbacks, stmts), (0, 0, 1));
    }
    drain_log(&log);
    // Nothing kept: one transaction per step that closes, never a rollback.
    let mut plan = Index::sweep_plan(&[], ms(now));
    let mut tx = 0;
    while idx.sweep_step(&mut plan).unwrap().is_some() {
        let (begins, rollbacks, stmts) = drain_log(&log);
        assert!(
            begins <= 1 && rollbacks == 0 && stmts <= 4 + EVENT_BATCH_ROWS,
            "{begins} {rollbacks} {stmts}"
        );
        tx += begins;
    }
    drain_log(&log);
    assert_eq!(tx, 2, "250 + 50");
    // Recovery: nothing open now, so no transaction at all; with rows open, one per step.
    assert_eq!(idx.recover_open_step().unwrap(), 0);
    assert_eq!(drain_log(&log), (0, 0, 1));
    bulk(&idx, "cam2", T, 10, 260, true);
    drain_log(&log);
    for want in [250u64, 10, 0] {
        assert_eq!(idx.recover_open_step().unwrap(), want);
        let (begins, rollbacks, _) = drain_log(&log);
        assert_eq!((begins, rollbacks), (usize::from(want > 0), 0));
    }
}

/// The close statement re-checks staleness itself (`updated_at < cutoff`): a candidate touched after
/// the candidate read, before the close, is not closed. Tested at the statement, because a step
/// reads and closes under one `&mut` and nothing can interleave inside it.
#[test]
fn the_close_statement_skips_a_candidate_touched_after_it_was_read() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 2, true); // ids 1 and 2, updated at T + 1000
    let cutoff = T + 5_000;
    idx.touch_events(&[eid(2)], ms(T + 6_000)).unwrap(); // fresh again: not stale at the cutoff
    let close = |id: i64| {
        idx.conn
            .execute(
                sql::CLOSE_STALE_EVENT,
                rusqlite::params![id, cutoff, EndReason::Abandoned.code()],
            )
            .unwrap()
    };
    assert_eq!(close(2), 0, "touched since: not closed");
    assert_eq!(close(1), 1, "still stale: closed");
    assert_eq!(close(1), 0, "already closed: not closed again");
}

/// Two plans stepped in turn (a timer that starts a run while the last is still stepping): the live
/// count is the floor, so the camera is never cut below its cap.
#[test]
fn two_plans_stepped_in_turn_never_cut_a_camera_below_its_cap() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 1000, false);
    let mut p1 = idx.prune_plan(&policy(500)).unwrap();
    let mut p2 = idx.prune_plan(&policy(500)).unwrap();
    let (mut d1, mut d2) = (false, false);
    for _ in 0..1000 {
        d1 = d1 || idx.prune_step(&mut p1).unwrap().is_none();
        d2 = d2 || idx.prune_step(&mut p2).unwrap().is_none();
        if d1 && d2 {
            break;
        }
    }
    assert!(d1 && d2);
    assert_eq!(n_rows(&idx), 500);
}

/// A segment that appears mid-run is honoured: the bound is read in every delete.
#[test]
fn rule_1_reads_the_oldest_segment_in_every_statement() {
    let (_f, mut idx) = open_new();
    seg(&mut idx, "cam1", T + 100_000_000);
    bulk(&idx, "cam1", T, 10, 600, false);
    let mut plan = idx.prune_plan(&policy(200_000)).unwrap();
    assert_eq!(
        idx.prune_step(&mut plan).unwrap().unwrap().recording_rule,
        250
    );
    seg(&mut idx, "cam1", T); // an older segment now covers every event
    while idx.prune_step(&mut plan).unwrap().is_some() {}
    assert_eq!(n_rows(&idx), 350);
}
