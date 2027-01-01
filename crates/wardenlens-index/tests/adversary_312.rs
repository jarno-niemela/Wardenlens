//! Adversarial tests for #312 (PR #427): the events table, the store and lister methods and the
//! retention of ADR 0007 section 8. Synthetic data on temp databases only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    clippy::assert_is_empty,
    clippy::cast_possible_truncation,
    clippy::explicit_counter_loop,
    clippy::format_collect,
    clippy::unnecessary_sort_by,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use rusqlite::Connection;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Change, EndReason, Event, EventCursor, EventEnd, EventFilter, EventId, EventKind, EventLimit,
    EventParts, EventSource, EventSources, PrunePolicy, Transition,
};
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_core::time::UnixMs;
use wardenlens_index::{CursorFault, Index, IndexError, SWEEP_STALE_MS};

const T: i64 = 1_700_000_000_000;
const HOUR: i64 = 3_600_000;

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

fn ev(id: u64, camera: &str, kind: EventKind, start: i64, end: Option<i64>, updated: i64) -> Event {
    let end = match end {
        None => EventEnd::Open,
        Some(at) => EventEnd::Closed {
            at: ms(at),
            reason: EndReason::Stopped,
        },
    };
    Event::new(EventParts {
        id: EventId::new(id).unwrap(),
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

fn apply(idx: &mut Index, e: Event) {
    idx.apply_event(&Transition {
        seq: 1,
        change: Change::Updated,
        event: e,
    })
    .unwrap();
}

/// Raw rows through SQLite (triggers fire), with the index closed.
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

fn ids_where(c: &Connection, sql: &str) -> Vec<i64> {
    c.prepare(sql)
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn seg(idx: &mut Index, camera: &str, start: i64) {
    idx.insert(
        &SegmentRecord::new(cam(camera), ms(start), 1000, 5, 1),
        Tier::Hot,
    )
    .unwrap();
}

// ---- retention rule 1 boundaries ----------------------------------------------------------------

#[test]
fn rule_1_keeps_an_event_that_ended_exactly_at_the_oldest_segment_start_and_every_open_row() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let s = T + 10 * HOUR;
    seg(&mut idx, "cam1", s);
    seg(&mut idx, "cam1", s + 60_000);
    // ended one ms before: deleted
    apply(
        &mut idx,
        ev(1, "cam1", EventKind::Motion, s - 5_000, Some(s - 1), s - 1),
    );
    // ended exactly at the start: kept (ADR: "ended_at_ms is before")
    apply(
        &mut idx,
        ev(2, "cam1", EventKind::Motion, s - 5_000, Some(s), s),
    );
    // started before, ended after: kept
    apply(
        &mut idx,
        ev(3, "cam1", EventKind::Person, s - 5_000, Some(s + 1), s + 1),
    );
    // open, started a day before: never pruned
    apply(
        &mut idx,
        ev(
            4,
            "cam1",
            EventKind::Motion,
            s - 24 * HOUR,
            None,
            s - 24 * HOUR,
        ),
    );
    // another camera without segments: rule 1 does not match it
    apply(
        &mut idx,
        ev(5, "cam2", EventKind::Motion, T, Some(T + 1), T + 1),
    );
    let r = idx
        .prune_events(&PrunePolicy::new(20_000).unwrap(), ms(s + 10 * HOUR))
        .unwrap();
    assert_eq!(r.recording_rule, 1);
    assert_eq!(r.camera_cap, 0);
    assert_eq!(r.backstop, 0);
    drop(idx);
    let c = raw(&f);
    assert_eq!(
        ids_where(&c, "SELECT id FROM events ORDER BY id"),
        vec![2, 3, 4, 5]
    );
    counts_equal_group_by(&c);
}

// ---- retention rule 2 boundaries ----------------------------------------------------------------

fn bulk_closed(c: &Connection, camera: &str, start: i64, n: i64) {
    c.execute(
        "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < ?3) \
         INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms) \
         SELECT ?1, 1, 1, ?2 + i * 1000, ?2 + i * 1000 + 10, 1, ?2 + i * 1000 + 10 FROM s",
        rusqlite::params![camera, start, n],
    )
    .unwrap();
}

#[test]
fn rule_2_at_the_cap_deletes_nothing_and_one_over_deletes_exactly_the_oldest() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    {
        let c = raw(&f);
        bulk_closed(&c, "at", T, 100);
        bulk_closed(&c, "over", T, 101);
    }
    let mut idx = Index::open(&f.path).unwrap();
    let r = idx
        .prune_events(&PrunePolicy::new(100).unwrap(), ms(T))
        .unwrap();
    assert_eq!(r.camera_cap, 1);
    drop(idx);
    let c = raw(&f);
    assert_eq!(
        count(&c, "SELECT count(*) FROM events WHERE camera_id = 'at'"),
        100
    );
    assert_eq!(
        count(&c, "SELECT count(*) FROM events WHERE camera_id = 'over'"),
        100
    );
    // the oldest one went
    assert_eq!(
        count(
            &c,
            "SELECT MIN(started_at_ms) FROM events WHERE camera_id = 'over'"
        ),
        T + 1000
    );
    counts_equal_group_by(&c);
}

#[test]
fn a_second_prune_run_right_after_the_first_deletes_nothing() {
    // Idempotence: once a run reached its quotas the next one with the same data has none.
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    {
        let c = raw(&f);
        for (i, cam) in ["a", "b", "c"].iter().enumerate() {
            bulk_closed(&c, cam, T, 300 + 170 * i as i64);
        }
    }
    let mut idx = Index::open(&f.path).unwrap();
    let p = PrunePolicy::new(200).unwrap();
    let r1 = idx.prune_events(&p, ms(T)).unwrap();
    assert_eq!(r1.camera_cap, 100 + 270 + 440);
    let r2 = idx.prune_events(&p, ms(T)).unwrap();
    assert_eq!((r2.recording_rule, r2.camera_cap, r2.backstop), (0, 0, 0));
    drop(idx);
    let c = raw(&f);
    counts_equal_group_by(&c);
}

#[test]
fn open_rows_are_never_pruned_by_any_rule_even_when_they_are_the_oldest() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    // 8 open rows that started long ago, then a segment newer than all of them.
    for i in 0..8u64 {
        let st = T + i as i64;
        apply(&mut idx, ev(1 + i, "cam1", EventKind::Motion, st, None, st));
    }
    seg(&mut idx, "cam1", T + 100 * HOUR);
    drop(idx);
    {
        let c = raw(&f);
        bulk_closed(&c, "cam1", T + 50 * HOUR, 200);
    }
    let mut idx = Index::open(&f.path).unwrap();
    let r = idx
        .prune_events(&PrunePolicy::new(100).unwrap(), ms(T))
        .unwrap();
    // rule 1 takes every closed row (they all ended before the segment); the open ones stay
    assert_eq!(r.recording_rule, 200);
    drop(idx);
    let c = raw(&f);
    assert_eq!(
        count(&c, "SELECT count(*) FROM events WHERE ended_at_ms IS NULL"),
        8
    );
    assert_eq!(count(&c, "SELECT count(*) FROM events"), 8);
    counts_equal_group_by(&c);
}

// ---- orphan sweep boundaries ----------------------------------------------------------------------

#[test]
fn the_sweep_boundary_is_strict_and_keep_wins() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let now = T + 10 * HOUR;
    let cut = now - SWEEP_STALE_MS;
    apply(&mut idx, ev(1, "cam1", EventKind::Motion, T, None, cut)); // at the cut-off: kept
    apply(&mut idx, ev(2, "cam1", EventKind::Motion, T, None, cut - 1)); // stale: closed
    apply(&mut idx, ev(3, "cam1", EventKind::Motion, T, None, cut - 1)); // stale, in keep
    apply(
        &mut idx,
        ev(4, "cam1", EventKind::Motion, cut - 10, None, cut - 1),
    ); // stale, short
    let n = idx
        .sweep_orphan_events(&[EventId::new(3).unwrap()], ms(now))
        .unwrap();
    assert_eq!(n, 2);
    let e1 = idx.get_event(EventId::new(1).unwrap()).unwrap().unwrap();
    assert!(e1.is_open());
    let e3 = idx.get_event(EventId::new(3).unwrap()).unwrap().unwrap();
    assert!(e3.is_open());
    let e2 = idx.get_event(EventId::new(2).unwrap()).unwrap().unwrap();
    // updated far more than an hour after the start: clamped at start + 1 h
    assert_eq!(e2.ended_at(), Some(ms(T + HOUR)));
    assert_eq!(e2.end_reason(), Some(EndReason::Abandoned));
    let e4 = idx.get_event(EventId::new(4).unwrap()).unwrap().unwrap();
    assert_eq!(e4.ended_at(), Some(ms(cut - 1)));
    // A real close after the sweep does not overwrite the abandoned one (W6).
    apply(
        &mut idx,
        ev(
            4,
            "cam1",
            EventKind::Motion,
            cut - 10,
            Some(cut + 5),
            cut + 5,
        ),
    );
    let e4 = idx.get_event(EventId::new(4).unwrap()).unwrap().unwrap();
    assert_eq!(e4.end_reason(), Some(EndReason::Abandoned));
}

// ---- listing: every row exactly once against the reference filter -----------------------------

/// A mixed table: three cameras, ties on start, closed rows of every length, old open rows.
fn mixed(idx: &mut Index) -> Vec<Event> {
    let kinds = [EventKind::Motion, EventKind::Person, EventKind::SmartEvent];
    let cams = ["a", "b", "c"];
    let mut out = Vec::new();
    let mut id = 1u64;
    for i in 0..120i64 {
        let start = T + (i / 3) * 600_000; // three rows share each start
        let camera = cams[(i % 3) as usize];
        let kind = kinds[(i % 7 % 3) as usize];
        let e = if i % 11 == 0 {
            ev(id, camera, kind, start - 5 * HOUR, None, start)
        } else {
            let len = (i * 997) % (HOUR + 1);
            ev(id, camera, kind, start, Some(start + len), start + len)
        };
        apply(idx, e.clone());
        out.push(e);
        id += 1;
    }
    out
}

fn walk(idx: &Index, f: &EventFilter, page: usize) -> Vec<u64> {
    let mut out = Vec::new();
    let mut cursor: Option<EventCursor> = None;
    for _ in 0..10_000 {
        let p = idx
            .list_events(f, EventLimit::new(page).unwrap(), cursor.as_ref())
            .unwrap();
        out.extend(p.items.iter().map(|e| e.id().get()));
        match p.next {
            Some(c) => cursor = Some(c),
            None => return out,
        }
    }
    panic!("listing did not terminate");
}

fn oracle(events: &[Event], f: &EventFilter) -> Vec<u64> {
    let mut m: Vec<&Event> = events.iter().filter(|e| f.matches(e)).collect();
    m.sort_by(|a, b| (b.started_at(), b.id()).cmp(&(a.started_at(), a.id())));
    m.iter().map(|e| e.id().get()).collect()
}

#[test]
fn every_filter_and_page_size_lists_exactly_the_oracle_rows_in_order() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let events = mixed(&mut idx);
    let bounds = [
        None,
        Some(T),
        Some(T + 3_000_000),
        Some(T + 4 * HOUR),
        Some(T + 9 * HOUR),
    ];
    for camera in [None, Some("a"), Some("c")] {
        for kinds in [
            vec![],
            vec![EventKind::Person],
            vec![EventKind::Motion, EventKind::SmartEvent],
        ] {
            for from in bounds {
                for to in bounds {
                    if let (Some(a), Some(b)) = (from, to)
                        && a > b
                    {
                        continue;
                    }
                    let filt = EventFilter::new(camera.map(cam), &kinds, from.map(ms), to.map(ms))
                        .unwrap();
                    let want = oracle(&events, &filt);
                    for page in [1, 2, 7, 1000] {
                        assert_eq!(
                            walk(&idx, &filt, page),
                            want,
                            "camera {camera:?} kinds {kinds:?} from {from:?} to {to:?} page {page}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn an_open_row_closing_between_pages_is_neither_repeated_nor_skipped() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    // ids 1..=6, all at the same start; 2 and 5 are open.
    for id in 1..=6u64 {
        let e = if id == 2 || id == 5 {
            ev(id, "a", EventKind::Motion, T, None, T)
        } else {
            ev(id, "a", EventKind::Motion, T, Some(T + 10), T + 10)
        };
        apply(&mut idx, e);
    }
    let filt = EventFilter::new(Some(cam("a")), &[], None, None).unwrap();
    let p1 = idx
        .list_events(&filt, EventLimit::new(2).unwrap(), None)
        .unwrap();
    let mut seen: Vec<u64> = p1.items.iter().map(|e| e.id().get()).collect();
    assert_eq!(seen, vec![6, 5]);
    // Both open rows close between pages (one is already listed, one is not).
    apply(
        &mut idx,
        ev(5, "a", EventKind::Motion, T, Some(T + 20), T + 20),
    );
    apply(
        &mut idx,
        ev(2, "a", EventKind::Motion, T, Some(T + 20), T + 20),
    );
    let mut cur = p1.next;
    while let Some(c) = cur {
        let p = idx
            .list_events(&filt, EventLimit::new(2).unwrap(), Some(&c))
            .unwrap();
        seen.extend(p.items.iter().map(|e| e.id().get()));
        cur = p.next;
    }
    assert_eq!(seen, vec![6, 5, 4, 3, 2, 1]);
}

#[test]
fn a_cursor_whose_row_was_pruned_still_continues_after_its_position() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    for id in 1..=10u64 {
        let st = T + id as i64 * 1000;
        apply(
            &mut idx,
            ev(id, "a", EventKind::Motion, st, Some(st + 1), st + 1),
        );
    }
    let filt = EventFilter::new(None, &[], None, None).unwrap();
    let p1 = idx
        .list_events(&filt, EventLimit::new(3).unwrap(), None)
        .unwrap();
    assert_eq!(p1.items.last().unwrap().id().get(), 8);
    // Rule 1 removes everything that ended before 8's start + 1 ms... i.e. ids 1 to 8.
    seg(&mut idx, "a", T + 8 * 1000 + 2);
    idx.prune_events(&PrunePolicy::new(20_000).unwrap(), ms(T))
        .unwrap();
    let p2 = idx
        .list_events(&filt, EventLimit::new(3).unwrap(), p1.next.as_ref())
        .unwrap();
    assert!(p2.items.is_empty());
    assert!(p2.next.is_none());
}

// ---- cursor strictness ------------------------------------------------------------------------

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

fn invalid(idx: &Index, filt: &EventFilter, token: &str) -> Option<CursorFault> {
    let c = EventCursor::from_token(token.to_owned()).unwrap();
    match idx.list_events(filt, EventLimit::new(5).unwrap(), Some(&c)) {
        Err(IndexError::InvalidCursor(f)) => Some(f),
        Err(e) => panic!("{token}: not InvalidCursor: {e:?}"),
        Ok(_) => None,
    }
}

#[test]
fn foreign_and_hand_made_cursors_are_invalid_cursor_never_another_error() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    apply(
        &mut idx,
        ev(1, "a", EventKind::Motion, T, Some(T + 1), T + 1),
    );
    let any = EventFilter::new(None, &[], None, None).unwrap();
    let one = EventFilter::new(Some(cam("a")), &[], None, None).unwrap();
    let all_mask: u16 = (1..=8).fold(0, |m, c| m | (1 << c));
    let tokens = [
        String::new(),
        "0".to_owned(),
        "zz".to_owned(),
        // a segment cursor (v1) for camera `a`
        hex(&format!("v1:{T}:1:a")),
        // the right shape with a 2^63 id
        hex(&format!("e1:{T}:9223372036854775808:{all_mask}:::")),
        // id 0
        hex(&format!("e1:{T}:0:{all_mask}:::")),
        // negative start
        hex(&format!("e1:-1:1:{all_mask}:::")),
        // a mask beyond u16
        hex(&format!("e1:{T}:1:65537:::")),
        // a missing field
        hex(&format!("e1:{T}:1:{all_mask}::")),
        // leading zero, plus sign, whitespace
        hex(&format!("e1:0{T}:1:{all_mask}:::")),
        hex(&format!("e1:+{T}:1:{all_mask}:::")),
        hex(&format!("e1: {T}:1:{all_mask}:::")),
        hex(&format!("e1:{T}:1:{all_mask}:::\n")),
        // an invalid camera id in the camera slot
        hex(&format!("e1:{T}:1:{all_mask}:::a b")),
        hex(&format!("e1:{T}:1:{all_mask}:::a\u{0}")),
        // NUL in the payload
        hex(&format!("e1:{T}:1\u{0}:{all_mask}:::")),
        // invalid UTF-8
        format!("{}ff", hex(&format!("e1:{T}:1:{all_mask}:::"))),
        // upper-case hex
        hex(&format!("e1:{T}:1:{all_mask}:::")).to_uppercase(),
        // non-ASCII in the token
        "é".repeat(4),
    ];
    for t in &tokens {
        assert!(invalid(&idx, &any, t).is_some(), "accepted {t:?} for any");
        assert!(invalid(&idx, &one, t).is_some(), "accepted {t:?} for one");
    }
    // A well-formed cursor of `any` used on `one`, and the other way round.
    let good_any = hex(&format!("e1:{T}:1:{all_mask}:::"));
    assert_eq!(invalid(&idx, &any, &good_any), None);
    assert_eq!(
        invalid(&idx, &one, &good_any),
        Some(CursorFault::WrongFilter)
    );
    let good_one = hex(&format!("e1:{T}:1:{all_mask}:::a"));
    assert_eq!(invalid(&idx, &one, &good_one), None);
    assert_eq!(
        invalid(&idx, &any, &good_one),
        Some(CursorFault::WrongFilter)
    );
    // Same kinds given in another order is the same filter.
    let k1 = EventFilter::new(None, &[EventKind::Person, EventKind::Motion], None, None).unwrap();
    let k2 = EventFilter::new(None, &[EventKind::Motion, EventKind::Person], None, None).unwrap();
    let mask = (1u16 << 1) | (1 << 2);
    let t = hex(&format!("e1:{T}:1:{mask}:::"));
    assert_eq!(invalid(&idx, &k1, &t), None);
    assert_eq!(invalid(&idx, &k2, &t), None);
    // An explicit list of every kind is not the "every kind" filter's cursor... or is it? Either is
    // fine semantically, but it must never be a server error.
    let every: Vec<EventKind> = EventKind::ALL
        .into_iter()
        .filter(|k| k.is_event_kind())
        .collect();
    let kall = EventFilter::new(None, &every, None, None).unwrap();
    let _ = invalid(&idx, &kall, &good_any);
}

// ---- migration ------------------------------------------------------------------------------

fn user_version(c: &Connection) -> i64 {
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_version_4_file_with_data_migrates_to_the_latest_and_a_newer_file_is_refused_untouched() {
    let f = fixture();
    {
        let mut idx = Index::open(&f.path).unwrap();
        seg(&mut idx, "cam1", T);
    }
    {
        let c = raw(&f);
        c.execute_batch(
            "ALTER TABLE cameras DROP COLUMN motion_detect; ALTER TABLE cameras DROP COLUMN motion_method; ALTER TABLE cameras DROP COLUMN motion_sensitivity; ALTER TABLE cameras DROP COLUMN motion_device; \
             DROP TABLE motion_masks; ALTER TABLE cameras DROP COLUMN registration; DROP TABLE event_recovery; DROP TABLE event_counts; DROP TABLE events; \
             DROP TRIGGER tokens_auth_ins; DROP TRIGGER tokens_auth_del; DROP TRIGGER tokens_auth_upd; \
             ALTER TABLE api_tokens DROP COLUMN role; \
             DROP TABLE sessions; DROP TABLE users; DROP TABLE auth_keys; DROP TABLE auth_generation; \
             PRAGMA user_version = 4;",
        )
        .unwrap();
        // AUTOINCREMENT bookkeeping left over from a dropped table must not confuse next_id.
    }
    {
        let idx = Index::open(&f.path).unwrap();
        assert_eq!(idx.next_event_id().unwrap().get(), 1);
    }
    {
        let c = raw(&f);
        assert_eq!(user_version(&c), 10);
        assert_eq!(count(&c, "SELECT count(*) FROM segments"), 1);
        // The CHECKs are live after the migration.
        for bad in [
            "INSERT INTO events (camera_id, kind, sources, started_at_ms, updated_at_ms) VALUES ('a', 0, 1, 1700000000000, 1700000000000)",
            "INSERT INTO events (camera_id, kind, sources, started_at_ms, updated_at_ms) VALUES ('a', 9, 1, 1700000000000, 1700000000000)",
            "INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms) VALUES ('a', 1, 1, 1700000000000, 1699999999999, 1, 1700000000000)",
            "INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms) VALUES ('a', 1, 1, 1700000000000, 1700003600001, 1, 1700000000000)",
            "INSERT INTO events (camera_id, kind, sources, started_at_ms, updated_at_ms) VALUES ('a', 1, 16, 1700000000000, 1700000000000)",
            "INSERT INTO events (camera_id, kind, sources, started_at_ms, updated_at_ms) VALUES ('', 1, 1, 1700000000000, 1700000000000)",
            "INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, updated_at_ms) VALUES ('a', 1, 1, 1700000000000, 1700000000001, 1700000000001)",
            "INSERT INTO events (camera_id, kind, sources, started_at_ms, updated_at_ms) VALUES ('a', 1, 1, 1700000000000, 1699999999999)",
        ] {
            assert!(c.execute(bad, []).is_err(), "accepted: {bad}");
        }
        assert_eq!(count(&c, "SELECT count(*) FROM events"), 0);
        c.execute_batch("PRAGMA user_version = 11;").unwrap();
    }
    let before = std::fs::read(&f.path).unwrap();
    assert!(
        Index::open(&f.path).is_err(),
        "a newer file must be refused"
    );
    let after = std::fs::read(&f.path).unwrap();
    assert!(before == after, "a refused newer file was modified");
}

// ---- counts consistency under a random-ish mix through the public API ------------------------

#[test]
fn counts_stay_equal_to_group_by_across_apply_recover_sweep_and_prune() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let cams = ["a", "b", "c", "d"];
    let mut next = 1u64;
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = |m: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % m
    };
    let mut open_ids: Vec<(u64, &str, i64)> = Vec::new();
    for step in 0..600i64 {
        let now = T + step * 10_000;
        match rnd(9) {
            0..=3 => {
                let c = cams[rnd(4) as usize];
                apply(&mut idx, ev(next, c, EventKind::Motion, now, None, now));
                open_ids.push((next, c, now));
                next += 1;
            }
            4 | 5 => {
                if !open_ids.is_empty() {
                    let (id, c, st) = open_ids.remove(rnd(open_ids.len() as u64) as usize);
                    apply(
                        &mut idx,
                        ev(id, c, EventKind::Motion, st, Some(now.min(st + HOUR)), now),
                    );
                    // a repeated close and a stale open are no-ops
                    apply(
                        &mut idx,
                        ev(id, c, EventKind::Motion, st, Some(now.min(st + HOUR)), now),
                    );
                    apply(&mut idx, ev(id, c, EventKind::Motion, st, None, st));
                }
            }
            6 => {
                let c = cams[rnd(4) as usize];
                // a duplicate segment start is refused; that is not what this test is about
                let _ = idx.insert(
                    &SegmentRecord::new(cam(c), ms(now - rnd(100) as i64 * 10_000), 1000, 5, 1),
                    Tier::Hot,
                );
            }
            7 => {
                idx.prune_events(&PrunePolicy::new(100).unwrap(), ms(now))
                    .unwrap();
            }
            _ => {
                let keep: Vec<EventId> = open_ids
                    .iter()
                    .filter(|_| rnd(2) == 0)
                    .map(|(i, _, _)| EventId::new(*i).unwrap())
                    .collect();
                idx.sweep_orphan_events(&keep, ms(now)).unwrap();
                // whatever the sweep closed is no longer ours to close
                open_ids.retain(|(i, _, _)| {
                    idx.get_event(EventId::new(*i).unwrap())
                        .unwrap()
                        .is_some_and(|e| e.is_open())
                });
            }
        }
    }
    idx.recover_open_events(ms(T)).unwrap();
    idx.prune_events(&PrunePolicy::new(100).unwrap(), ms(T))
        .unwrap();
    drop(idx);
    let c = raw(&f);
    counts_equal_group_by(&c);
    assert_eq!(
        count(&c, "SELECT count(*) FROM events WHERE ended_at_ms IS NULL"),
        0
    );
}

// ---- next_id ----------------------------------------------------------------------------------

#[test]
fn next_id_stays_above_every_id_ever_stored_after_out_of_order_applies_and_prunes() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    apply(
        &mut idx,
        ev(500, "a", EventKind::Motion, T, Some(T + 1), T + 1),
    );
    apply(
        &mut idx,
        ev(7, "a", EventKind::Motion, T, Some(T + 1), T + 1),
    );
    seg(&mut idx, "a", T + HOUR);
    idx.prune_events(&PrunePolicy::new(20_000).unwrap(), ms(T))
        .unwrap();
    assert!(idx.get_event(EventId::new(500).unwrap()).unwrap().is_none());
    assert_eq!(idx.next_event_id().unwrap().get(), 501);
    drop(idx);
    let idx = Index::open(&f.path).unwrap();
    assert_eq!(idx.next_event_id().unwrap().get(), 501);
}

// ---- the sweep's keep set is the ADR's, not only the engine's open set --------------------------

/// ADR 0007 section 6: the sweep drops from its candidates "the engine's open ids, the write queue's
/// ids **and the in-flight ids**". The write queue holds up to 65,536 entries (`Closed` is always
/// accepted above the 8,192 soft limit), so `keep` can legitimately exceed `MAX_ENGINE_KEYS`
/// after a store outage. The sweep must still run and must still keep every id in `keep`.
#[test]
fn the_sweep_accepts_a_keep_set_as_large_as_the_write_queue_and_keeps_its_rows() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let now = T + 10 * HOUR;
    let stale = now - SWEEP_STALE_MS - 1;
    // Row 1 is stale and open; its `Closed` is still queued (it is in `keep`). Row 2 is an orphan.
    apply(&mut idx, ev(1, "cam1", EventKind::Motion, T, None, stale));
    apply(&mut idx, ev(2, "cam1", EventKind::Motion, T, None, stale));
    // 8,192 open events in the engine plus 1,000 queued `Closed`s of other ids, plus row 1.
    let keep: Vec<EventId> = (1..=1u64)
        .chain(10..10 + 8_192 + 1_000)
        .map(|i| EventId::new(i).unwrap())
        .collect();
    assert!(keep.len() > wardenlens_index::MAX_EVENT_IDS);
    let closed = idx.sweep_orphan_events(&keep, ms(now));
    assert_eq!(
        closed.map_err(|e| format!("{e:?}")),
        Ok(1),
        "the sweep refused an ADR-sized keep set"
    );
    assert!(
        idx.get_event(EventId::new(1).unwrap())
            .unwrap()
            .unwrap()
            .is_open()
    );
}
