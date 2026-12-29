//! Adversarial tests for #312 round 2 (PR #427 at f92a422): the step API of retention, the sweep
//! and recovery under interleaved writers, and `CountRepair` under `SQLITE_BUSY`. Temp databases only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use rusqlite::Connection;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Change, EndReason, Event, EventEnd, EventId, EventKind, EventParts, EventSource, EventSources,
    PrunePolicy, PruneReport, Transition,
};
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_core::time::UnixMs;
use wardenlens_index::{CountRepair, EVENT_BATCH_ROWS, Index, SWEEP_STALE_MS};

const T: i64 = 1_700_000_000_000;

struct Fx {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn fixture() -> Fx {
    let d = tempfile::tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = d.path().join("index.db");
    Fx { _dir: d, path }
}

fn cam(s: &str) -> CameraId {
    CameraId::new(s).unwrap()
}

fn ms(n: i64) -> UnixMs {
    UnixMs::new(n).unwrap()
}

fn eid(n: u64) -> EventId {
    EventId::new(n).unwrap()
}

fn ev(id: u64, camera: &str, start: i64, end: Option<i64>, updated: i64) -> Event {
    let end = match end {
        None => EventEnd::Open,
        Some(at) => EventEnd::Closed {
            at: ms(at),
            reason: EndReason::Stopped,
        },
    };
    Event::new(EventParts {
        id: eid(id),
        camera: cam(camera),
        kind: EventKind::Motion,
        sources: EventSources::of(EventSource::Onvif),
        started_at: ms(start),
        end,
        updated_at: ms(updated),
        verdict: wardenlens_core::events::Verdict::None,
    })
    .unwrap()
}

fn apply(idx: &mut Index, e: Event) {
    idx.apply_event(&Transition {
        seq: 1,
        change: Change::Updated,
        event: e,
    })
    .unwrap();
}

/// `n` closed rows on `camera`, ids from `first`, starts 1 s apart from `start`.
fn closed_rows(idx: &mut Index, camera: &str, first: u64, start: i64, n: u64) {
    for i in 0..n {
        let s = start + (i as i64) * 1000;
        apply(idx, ev(first + i, camera, s, Some(s + 500), s + 500));
    }
}

fn policy(cap: u32) -> PrunePolicy {
    PrunePolicy::new(cap).unwrap()
}

fn raw(f: &Fx) -> Connection {
    Connection::open(&f.path).unwrap()
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn counts_equal_group_by(c: &Connection) {
    let a: Vec<(String, i64)> = c
        .prepare("SELECT camera_id, n FROM event_counts WHERE n != 0 ORDER BY camera_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let b: Vec<(String, i64)> = c
        .prepare("SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id ORDER BY camera_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(a, b, "event_counts drifted from GROUP BY");
}

fn add(a: &mut PruneReport, r: PruneReport) {
    a.recording_rule += r.recording_rule;
    a.camera_cap += r.camera_cap;
    a.backstop += r.backstop;
}

fn drain(idx: &mut Index, plan: &mut wardenlens_index::PrunePlan) -> PruneReport {
    let mut total = PruneReport::default();
    for _ in 0..100_000 {
        match idx.prune_step(plan).unwrap() {
            Some(r) => add(&mut total, r),
            None => return total,
        }
    }
    panic!("prune steps did not terminate");
}

// ---- double deletion ---------------------------------------------------------------------------

/// Two retention runs whose steps interleave (a timer that starts a run while the previous one is
/// still stepping under the shared lock) must not both take the same quota: the cap is a floor on
/// what the camera keeps, not only a ceiling.
#[test]
fn two_retention_plans_stepped_in_turn_never_cut_a_camera_below_its_cap() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    closed_rows(&mut idx, "cam1", 1, T, 1000);
    let mut p1 = idx.prune_plan(&policy(500)).unwrap();
    let mut p2 = idx.prune_plan(&policy(500)).unwrap();
    let mut done1 = false;
    let mut done2 = false;
    for _ in 0..10_000 {
        if !done1 {
            done1 = idx.prune_step(&mut p1).unwrap().is_none();
        }
        if !done2 {
            done2 = idx.prune_step(&mut p2).unwrap().is_none();
        }
        if done1 && done2 {
            break;
        }
    }
    drop(idx);
    let c = raw(&f);
    assert_eq!(
        count(&c, "SELECT count(*) FROM events WHERE camera_id = 'cam1'"),
        500,
        "the camera was cut below its cap of 500"
    );
}

/// The step docs say rows deleted between steps are safe. A partial delete by someone else (not
/// enough to make the next statement short) must not be added on top of the plan's quota.
#[test]
fn rows_deleted_by_someone_else_between_steps_are_not_deleted_again_from_the_quota() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    closed_rows(&mut idx, "cam1", 1, T, 1000);
    let mut plan = idx.prune_plan(&policy(500)).unwrap();
    let first = idx.prune_step(&mut plan).unwrap().unwrap();
    assert_eq!(first.camera_cap, 250);
    // Another run (or a tool) takes the next 200 oldest rows.
    drop(idx);
    raw(&f)
        .execute("DELETE FROM events WHERE id > 250 AND id <= 450", [])
        .unwrap();
    let mut idx = Index::open(&f.path).unwrap();
    drain(&mut idx, &mut plan);
    drop(idx);
    let c = raw(&f);
    assert_eq!(
        count(&c, "SELECT count(*) FROM events"),
        500,
        "rows deleted between steps were taken again from the plan's quota"
    );
}

// ---- interleaved writers -----------------------------------------------------------------------

/// Between every prune step the writer opens new events, touches open ones, closes some old open
/// rows and inserts new closed rows. Open rows never go, no row written after the plan goes, the
/// run terminates and the counts equal GROUP BY.
#[test]
fn a_writer_between_every_prune_step_loses_nothing_it_wrote_and_counts_hold() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let cams = ["a", "b", "c"];
    let mut next = 1u64;
    let mut old_open: Vec<(u64, &str, i64)> = Vec::new();
    for (k, c) in cams.iter().enumerate() {
        closed_rows(&mut idx, c, next, T + k as i64, 600);
        next += 600;
        for j in 0..40u64 {
            let s = T + 1_000_000 + j as i64;
            apply(&mut idx, ev(next, c, s, None, s));
            old_open.push((next, c, s));
            next += 1;
        }
    }
    // A segment on "a" so rule 1 runs too: rows of "a" that ended before it go.
    idx.insert(
        &SegmentRecord::new(cam("a"), ms(T + 100_000), 1000, 5, 1),
        Tier::Hot,
    )
    .unwrap();
    let first_new = next;
    let mut plan = idx.prune_plan(&policy(100)).unwrap();
    let mut new_open: Vec<EventId> = Vec::new();
    let mut steps = 0;
    while idx.prune_step(&mut plan).unwrap().is_some() {
        steps += 1;
        assert!(steps < 1000, "did not terminate");
        // The writer between steps.
        let now = T + 50_000_000 + steps * 10_000;
        for c in cams {
            apply(&mut idx, ev(next, c, now, None, now));
            new_open.push(eid(next));
            next += 1;
            apply(&mut idx, ev(next, c, now, Some(now + 1), now + 1));
            next += 1;
        }
        idx.touch_events(&new_open, ms(now + 2)).unwrap();
        // Close one old open row per step: it becomes prunable mid-plan.
        if let Some((id, c, s)) = old_open.pop() {
            apply(&mut idx, ev(id, c, s, Some(s + 10), now));
        }
    }
    drop(idx);
    let c = raw(&f);
    counts_equal_group_by(&c);
    let new_rows = count(
        &c,
        &format!("SELECT count(*) FROM events WHERE id >= {first_new}"),
    );
    assert_eq!(
        new_rows,
        (next - first_new) as i64,
        "a row written after the plan was pruned"
    );
    for (id, _, _) in &old_open {
        assert_eq!(
            count(&c, &format!("SELECT count(*) FROM events WHERE id = {id}")),
            1,
            "open row {id} was pruned"
        );
    }
}

/// The sweep, stepped, with new events applied and old ones closed between steps: a fresh row is
/// never closed, a kept row is never closed, rows closed by the writer keep their own end, and
/// every stale unkept row is closed as abandoned.
#[test]
fn a_writer_between_sweep_steps_never_loses_a_fresh_or_kept_row() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let now = T + 10_000_000;
    // 700 stale open rows; keep every 3rd.
    for id in 1..=700u64 {
        apply(&mut idx, ev(id, "cam1", T + id as i64, None, T + id as i64));
    }
    let keep: Vec<EventId> = (1..=700u64).filter(|i| i % 3 == 0).map(eid).collect();
    let mut plan = Index::sweep_plan(&keep, ms(now));
    let mut next = 10_000u64;
    let mut steps = 0;
    let mut writer_closed = Vec::new();
    while idx.sweep_step(&mut plan).unwrap().is_some() {
        steps += 1;
        assert!(steps < 100, "sweep did not terminate");
        // A new event opens now (fresh), with a higher id than any candidate.
        apply(&mut idx, ev(next, "cam1", now, None, now));
        next += 1;
        // The writer closes an unkept stale row ahead of the sweep with its own reason.
        let id = 700 - steps as u64 * 7 + 1;
        if !id.is_multiple_of(3) && id > steps as u64 * EVENT_BATCH_ROWS as u64 {
            apply(
                &mut idx,
                Event::new(EventParts {
                    id: eid(id),
                    camera: cam("cam1"),
                    kind: EventKind::Motion,
                    sources: EventSources::of(EventSource::Onvif),
                    started_at: ms(T + id as i64),
                    end: EventEnd::Closed {
                        at: ms(T + id as i64 + 5),
                        reason: EndReason::Stopped,
                    },
                    updated_at: ms(now),
                    verdict: wardenlens_core::events::Verdict::None,
                })
                .unwrap(),
            );
            writer_closed.push(id);
        }
    }
    assert!(steps <= 4, "{steps} steps for 700 rows");
    drop(idx);
    let c = raw(&f);
    counts_equal_group_by(&c);
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM events WHERE id >= 10000 AND ended_at_ms IS NULL"
        ),
        (next - 10_000) as i64,
        "a fresh event was closed"
    );
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM events WHERE id <= 700 AND id % 3 = 0 AND ended_at_ms IS NULL"
        ),
        233,
        "a kept row was closed"
    );
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM events WHERE id <= 700 AND id % 3 != 0 AND ended_at_ms IS NULL"
        ),
        0,
        "a stale unkept row survived"
    );
    for id in writer_closed {
        assert_eq!(
            count(
                &c,
                &format!("SELECT end_reason FROM events WHERE id = {id}")
            ),
            i64::from(EndReason::Stopped.code()),
            "row {id}: the sweep overwrote the writer's close"
        );
    }
}

/// Every row kept: the plan still advances and ends, and writes nothing.
#[test]
fn a_sweep_where_every_stale_row_is_kept_terminates_and_writes_nothing() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    for id in 1..=1001u64 {
        apply(&mut idx, ev(id, "cam1", T, None, T));
    }
    let keep: Vec<EventId> = (1..=1001u64).map(eid).collect();
    let mut plan = Index::sweep_plan(&keep, ms(T + SWEEP_STALE_MS + 1));
    let mut steps = 0;
    while let Some(n) = idx.sweep_step(&mut plan).unwrap() {
        assert_eq!(n, 0);
        steps += 1;
        assert!(steps <= 5, "sweep did not terminate");
    }
    assert_eq!(idx.sweep_step(&mut plan).unwrap(), None, "done stays done");
}

/// Recovery steps while the table changes: rows closed by someone else between steps are not
/// re-closed, and the loop ends once fewer than a batch is closed.
#[test]
fn recovery_steps_terminate_and_never_rewrite_an_already_closed_row() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    for id in 1..=600u64 {
        apply(
            &mut idx,
            ev(id, "cam1", T + id as i64, None, T + id as i64 + 7),
        );
    }
    let n = idx.recover_open_step().unwrap();
    assert_eq!(n, EVENT_BATCH_ROWS as u64);
    // The writer closes 300 of the remaining open rows itself.
    let open: Vec<i64> = {
        drop(idx);
        let c = raw(&f);
        let v = c
            .prepare("SELECT id FROM events WHERE ended_at_ms IS NULL ORDER BY id LIMIT 300")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        idx = Index::open(&f.path).unwrap();
        v
    };
    for id in &open {
        let id = *id as u64;
        apply(
            &mut idx,
            ev(
                id,
                "cam1",
                T + id as i64,
                Some(T + id as i64 + 1),
                T + id as i64 + 1,
            ),
        );
    }
    let mut steps = 0;
    let mut total = n;
    loop {
        let k = idx.recover_open_step().unwrap();
        total += k;
        steps += 1;
        assert!(steps < 10);
        if k < EVENT_BATCH_ROWS as u64 {
            break;
        }
    }
    assert_eq!(total, 300);
    drop(idx);
    let c = raw(&f);
    assert_eq!(
        count(&c, "SELECT count(*) FROM events WHERE ended_at_ms IS NULL"),
        0
    );
    assert_eq!(
        count(
            &c,
            &format!(
                "SELECT count(*) FROM events WHERE end_reason = {}",
                EndReason::Stopped.code()
            )
        ),
        300,
        "a writer's close was rewritten by recovery"
    );
}

// ---- a camera removed mid-plan -----------------------------------------------------------------

/// The camera's segments (and registry row) go between rule-1 steps: the plan neither errors nor
/// loops, and open rows stay.
#[test]
fn a_camera_whose_segments_are_deleted_mid_plan_finishes_cleanly() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    closed_rows(&mut idx, "cam1", 1, T, 600);
    apply(&mut idx, ev(5000, "cam1", T, None, T));
    let s = idx
        .insert(
            &SegmentRecord::new(cam("cam1"), ms(T + 10_000_000), 1000, 5, 1),
            Tier::Hot,
        )
        .unwrap();
    let mut plan = idx.prune_plan(&policy(100)).unwrap();
    let r = idx.prune_step(&mut plan).unwrap().unwrap();
    assert_eq!(r.recording_rule, 250);
    idx.delete(s).unwrap();
    let rest = drain(&mut idx, &mut plan);
    assert!(rest.recording_rule + rest.camera_cap <= 350, "{rest:?}");
    drop(idx);
    let c = raw(&f);
    assert_eq!(count(&c, "SELECT count(*) FROM events WHERE id = 5000"), 1);
    counts_equal_group_by(&c);
}

/// A segment older than the one the plan read appears mid-plan (a recorder whose clock was
/// stepped back, or a late write): rule 1 must not delete events that the camera's recordings now
/// cover. The plan caches the bound, so it deletes against the stale, later bound.
#[test]
fn an_older_segment_appearing_mid_plan_is_honoured_by_rule_1() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    closed_rows(&mut idx, "cam1", 1, T, 600);
    idx.insert(
        &SegmentRecord::new(cam("cam1"), ms(T + 10_000_000), 1000, 5, 1),
        Tier::Hot,
    )
    .unwrap();
    let mut plan = idx.prune_plan(&policy(200_000)).unwrap();
    let r = idx.prune_step(&mut plan).unwrap().unwrap();
    assert_eq!(r.recording_rule, 250);
    // Now the oldest segment starts at T: no event ended before it.
    idx.insert(
        &SegmentRecord::new(cam("cam1"), ms(T), 1000, 5, 1),
        Tier::Hot,
    )
    .unwrap();
    let rest = drain(&mut idx, &mut plan);
    assert_eq!(
        rest.recording_rule, 0,
        "rule 1 deleted events covered by the camera's oldest segment"
    );
}

// ---- partial runs and counts -------------------------------------------------------------------

/// A plan abandoned half-way, then a new plan: the counts stay exact and the second run finishes
/// the job without over-deleting.
#[test]
fn an_abandoned_plan_then_a_fresh_one_ends_exactly_at_the_cap() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    closed_rows(&mut idx, "cam1", 1, T, 900);
    closed_rows(&mut idx, "cam2", 2000, T, 300);
    let mut p1 = idx.prune_plan(&policy(100)).unwrap();
    idx.prune_step(&mut p1).unwrap().unwrap();
    idx.prune_step(&mut p1).unwrap().unwrap();
    drop(p1);
    let mut p2 = idx.prune_plan(&policy(100)).unwrap();
    drain(&mut idx, &mut p2);
    drop(idx);
    let c = raw(&f);
    counts_equal_group_by(&c);
    assert_eq!(
        count(&c, "SELECT count(*) FROM events WHERE camera_id='cam1'"),
        100
    );
    assert_eq!(
        count(&c, "SELECT count(*) FROM events WHERE camera_id='cam2'"),
        100
    );
    // The newest 100 of each remain.
    assert_eq!(
        count(&c, "SELECT min(id) FROM events WHERE camera_id='cam1'"),
        801
    );
}

// ---- CountRepair under SQLITE_BUSY ---------------------------------------------------------------

#[test]
fn count_repair_under_a_held_write_lock_is_busy_and_changes_nothing() {
    let f = fixture();
    {
        let mut idx = Index::open(&f.path).unwrap();
        closed_rows(&mut idx, "cam1", 1, T, 5);
    }
    {
        let c = raw(&f);
        c.execute(
            "UPDATE event_counts SET n = 99 WHERE camera_id = 'cam1'",
            [],
        )
        .unwrap();
        c.execute("INSERT INTO event_counts VALUES ('ghost', 7)", [])
            .unwrap();
    }
    let mut idx = Index::open(&f.path).unwrap();
    let holder = raw(&f);
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let got = idx.repair_event_counts().unwrap();
    assert_eq!(got, CountRepair::Busy);
    holder.execute_batch("ROLLBACK").unwrap();
    let c = raw(&f);
    assert_eq!(
        count(&c, "SELECT n FROM event_counts WHERE camera_id='cam1'"),
        99
    );
    assert_eq!(
        count(&c, "SELECT n FROM event_counts WHERE camera_id='ghost'"),
        7
    );
    // And once the lock is free, it repairs.
    assert!(matches!(
        idx.repair_event_counts().unwrap(),
        CountRepair::Repaired(_)
    ));
    counts_equal_group_by(&c);
    assert_eq!(idx.repair_event_counts().unwrap(), CountRepair::Unchanged);
}
