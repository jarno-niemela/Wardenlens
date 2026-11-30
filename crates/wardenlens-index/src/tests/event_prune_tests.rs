//! Event retention (ADR 0007 section 8 rules 1 to 3, W8, W9) and the query plans of the event
//! statements (invariant 6).

use wardenlens_core::events::{
    BACKSTOP_ROWS, EndReason, EventFilter, EventKind, EventLimit, PrunePolicy, PruneReport,
    backstop_cuts,
};
use wardenlens_core::storage::{SegmentIndex, Tier};

use super::event_tests::*;
use super::*;
use crate::{EVENT_BATCH_ROWS, sql};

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
    let r = idx.prune_with_backstop(policy(1000), 300).unwrap();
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
    let r = idx.prune_with_backstop(policy(300), 500).unwrap();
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
        idx.prune_with_backstop(policy(1000), 300).unwrap(),
        PruneReport::default()
    );
    // One over: the largest (all open, nothing to give) is cut, so nothing goes at all.
    bulk(&idx, "cam-b", T + 5_000_000, 10, 1, false);
    let r = idx.prune_with_backstop(policy(1000), 300).unwrap();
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
    let r = idx.prune_with_backstop(policy(200_000), backstop).unwrap();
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
            &"cam1", &0_i64, &1_i64, &2_i64, &3_i64, &4_i64, &5_i64, &6_i64,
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
        &[&0_i64, &1_i64, &2_i64, &3_i64, &4_i64, &5_i64, &6_i64],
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
            vec![&"cam1" as &dyn rusqlite::ToSql, &1_i64, &250_i64],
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
    let p = plan(&idx, sql::EVENT_COUNTS, &[&100_i64]);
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
