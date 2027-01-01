//! The motion mask in the store (ticket #826, ADR 0017 section 4): migration 8, the two separate
//! values, their limits, the revision of the areas and the removal with the camera.

use rusqlite::params;
use rusqlite::types::Value;
use wardenlens_core::motion::{Mode, MotionMask};
use wardenlens_core::storage::{SegmentIndex, Tier};

use super::camera_tests::{at, catalogue, generation, simple};
use super::event_prune_tests::{drain_log, trace};
use super::*;
use crate::error::IndexError;
use crate::migrate::MIGRATIONS;
use crate::{
    AreasRevision, CameraRecord, MAX_AREAS_BYTES, MAX_LEARNED_BYTES, MaskAreas, MaskFate,
    Registration,
};

const NEVER: AreasRevision = AreasRevision::new(0);

fn add(idx: &mut Index, id: &str, now: i64) -> Registration {
    let cat = catalogue();
    idx.insert_camera(&simple(id), &cat, at(now)).unwrap();
    registration(idx, id)
}

fn registration(idx: &Index, id: &str) -> Registration {
    let stored = idx.get_camera(&cam(id), &catalogue()).unwrap().unwrap();
    stored.registration()
}

/// An index with the camera `cam1`.
fn with_camera() -> (Fixture, Index, Registration) {
    let (f, mut idx) = open_new();
    let of = add(&mut idx, "cam1", BASE);
    (f, idx, of)
}

fn learned(idx: &Index, id: &str) -> Option<Vec<u8>> {
    idx.learned_mask(&registration(idx, id)).unwrap()
}

fn areas(idx: &Index, id: &str) -> Option<(Vec<u8>, u64)> {
    idx.mask_areas(&registration(idx, id))
        .unwrap()
        .map(|a| (a.bytes, a.revision.get()))
}

fn rows(c: &rusqlite::Connection) -> i64 {
    c.query_row("SELECT count(*) FROM motion_masks", [], |r| r.get(0))
        .unwrap()
}

// ---- migration 8 ------------------------------------------------------------------------------

/// Every row of the tables that a version 7 index has data in, as text.
fn old_rows(c: &rusqlite::Connection) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT concat_ws('|', id, model, rtsp_port, main_path, created_at_ms) FROM cameras ORDER BY id",
        "SELECT concat_ws('|', id, camera_id, started_at_ms, bytes) FROM segments ORDER BY id",
        "SELECT concat_ws('|', id, camera_id, started_at_ms, verdict, filter_reason) FROM events ORDER BY id",
        "SELECT concat_ws('|', camera_id, n) FROM event_counts ORDER BY camera_id",
    ] {
        let mut s = c.prepare(sql).unwrap();
        out.extend(
            s.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap),
        );
    }
    out
}

#[test]
fn a_version_7_index_with_data_migrates_and_its_cameras_have_no_mask_yet() {
    let f = fixture();
    {
        let mut idx = Index::open_with(&f.path, &MIGRATIONS[..7], || {}).unwrap();
        idx.conn
            .execute_batch(
                "INSERT INTO cameras VALUES \
                 ('cam1', 'acme/c1', 554, '/main', NULL, 1700000000000, 1700000000000, 0), \
                 ('cam2', 'acme/c1', 554, '/main', NULL, 1700000000001, 1700000000001, 0)",
            )
            .unwrap();
        idx.insert(&rec("cam1", BASE, 1000, 5, 1), Tier::Hot)
            .unwrap();
        idx.conn
            .execute(
                "INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, \
                 updated_at_ms, verdict, filter_reason) VALUES ('cam1', 1, 1, ?1, ?1, 1, ?1, 3, 1)",
                [BASE],
            )
            .unwrap();
    }
    let before = old_rows(&raw(&f.path));
    assert_eq!(before.len(), 5);
    let mut idx = Index::open(&f.path).unwrap();
    assert_eq!(old_rows(&idx.conn), before);
    assert_eq!(rows(&idx.conn), 0);
    assert_eq!(learned(&idx, "cam1"), None);
    assert_eq!(areas(&idx, "cam1"), None);
    // A camera from before can have a mask.
    let of = registration(&idx, "cam2");
    assert_ne!(of.number, registration(&idx, "cam1").number);
    assert_ne!(of.number, 0, "the migration gave it a number");
    idx.save_learned_mask(&of, b"x").unwrap();
    assert_eq!(learned(&idx, "cam2").unwrap(), b"x");
}

#[test]
fn a_build_of_an_older_version_refuses_a_version_9_index_and_leaves_it_alone() {
    let (f, mut idx, of) = with_camera();
    idx.save_learned_mask(&of, b"x").unwrap();
    drop(idx);
    let before = snapshot(f.dir.path());
    for older in [7, 8] {
        let err = Index::open_with(&f.path, &MIGRATIONS[..older], || {}).unwrap_err();
        assert!(
            matches!(err, IndexError::SchemaTooNew { found: 10, supported }
                if usize::try_from(supported) == Ok(older)),
            "{err:?}"
        );
        assert_eq!(before, snapshot(f.dir.path()));
    }
}

/// Every user and login, without the mark "must change the password".
fn people_of(c: &rusqlite::Connection) -> String {
    c.query_row(
        "SELECT u.id || u.name || u.role || u.password_hash || u.disabled || u.created_at_ms || \
         u.password_changed_at_ms || u.preferences || hex(s.digest) || s.created_at_ms || \
         s.last_seen_ms || s.expires_at_ms FROM users u JOIN sessions s ON s.user_id = u.id",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// Going back without a snapshot, to a build of version 9, 8, 7 or 6 (for a system that got several in
/// one update). Lost are the mark "must change the password", before 9 also the motion settings,
/// before 8 also the masks and before 7 also the verdicts; the rest stays.
/// These are the statements of the pull request.
#[test]
fn the_rollback_statements_give_an_index_that_the_older_build_opens() {
    let to_9 = "ALTER TABLE users DROP COLUMN must_change_password;";
    let to_8 = "ALTER TABLE cameras DROP COLUMN motion_detect; ALTER TABLE cameras DROP COLUMN motion_method; \
                ALTER TABLE cameras DROP COLUMN motion_sensitivity; ALTER TABLE cameras DROP COLUMN motion_device;";
    let to_7 = "DROP TABLE motion_masks; ALTER TABLE cameras DROP COLUMN registration;";
    let to_6 = "DROP TABLE event_recovery; DROP INDEX events_filtered; DROP INDEX events_pending; \
                ALTER TABLE events DROP COLUMN filter_reason; ALTER TABLE events DROP COLUMN verdict;";
    for (version, statements) in [
        (9, to_9.to_owned()),
        (8, format!("{to_9} {to_8}")),
        (7, format!("{to_9} {to_8} {to_7}")),
        (6, format!("{to_9} {to_8} {to_7} {to_6}")),
    ] {
        let (f, mut idx, of) = with_camera();
        idx.save_learned_mask(&of, b"x").unwrap();
        idx.insert(&rec("cam1", BASE, 1000, 5, 1), Tier::Hot)
            .unwrap();
        idx.conn
            .execute(
                "INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, \
                 updated_at_ms, verdict, filter_reason) VALUES ('cam1', 1, 1, ?1, ?1, 1, ?1, 3, 1)",
                [BASE],
            )
            .unwrap();
        idx.conn
            .execute_batch(
                "INSERT INTO users (id, name, role, password_hash, created_at_ms, \
                 password_changed_at_ms, must_change_password) VALUES (7, 'ann', 2, '$x', 1700000000001, \
                 1700000000002, 1); \
                 INSERT INTO sessions VALUES (zeroblob(32), 7, 1700000000003, 1700000000004, \
                 1700000000005);",
            )
            .unwrap();
        let people = people_of(&idx.conn);
        drop(idx);
        raw(&f.path)
            .execute_batch(&format!(
                "BEGIN; {statements} PRAGMA user_version = {version}; COMMIT;"
            ))
            .unwrap();
        let old = &MIGRATIONS[..version];
        drop(Index::open_with(&f.path, old, || {}).unwrap());
        for table in ["cameras", "segments", "events", "event_counts"] {
            let n: i64 = raw(&f.path)
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1, "{table} at {version}");
        }
        assert_eq!(people_of(&raw(&f.path)), people, "at {version}");
        // And forward again; only the mark of the user is gone.
        let mask = (version >= 8).then(|| b"x".to_vec());
        let idx = Index::open(&f.path).unwrap();
        assert_eq!(learned(&idx, "cam1"), mask);
        assert_eq!(people_of(&idx.conn), people);
        assert_eq!(idx.list_users().unwrap().len(), 1);
        assert!(!idx.list_users().unwrap()[0].must_change_password);
    }
}

// ---- two separate values ------------------------------------------------------------------------

#[test]
fn learned_state_and_areas_are_written_and_read_separately_in_any_order() {
    // Which of the two each step writes.
    for steps in [
        [true, false, true, false],
        [false, true, false, true],
        [true, true, false, false],
        [false, false, true, true],
    ] {
        let (f, mut idx, of) = with_camera();
        let other = add(&mut idx, "cam2", BASE);
        idx.save_learned_mask(&other, b"other").unwrap();
        idx.save_mask_areas(&other, NEVER, b"other areas").unwrap();
        let (mut want_learned, mut want_areas) = (None, None);
        for (n, is_learned) in steps.into_iter().enumerate() {
            let value = vec![u8::try_from(n).unwrap(); 5000 * usize::from(is_learned) + 7];
            if is_learned {
                idx.save_learned_mask(&of, &value).unwrap();
                want_learned = Some(value);
            } else {
                let revision = want_areas.as_ref().map_or(0, |(_, r)| *r);
                let new = idx
                    .save_mask_areas(&of, AreasRevision::new(revision), &value)
                    .unwrap();
                assert_eq!(new.get(), revision + 1);
                want_areas = Some((value, revision + 1));
            }
            assert_eq!(learned(&idx, "cam1"), want_learned, "{steps:?} {n}");
            assert_eq!(areas(&idx, "cam1"), want_areas, "{steps:?} {n}");
        }
        drop(idx);
        let idx = Index::open(&f.path).unwrap();
        assert_eq!(learned(&idx, "cam1"), want_learned);
        assert_eq!(areas(&idx, "cam1"), want_areas);
        assert_eq!(learned(&idx, "cam2").unwrap(), b"other");
        assert_eq!(areas(&idx, "cam2"), Some((b"other areas".to_vec(), 1)));
    }
}

#[test]
fn a_mask_of_core_round_trips() {
    let (_f, mut idx, of) = with_camera();
    let bytes = MotionMask::new().to_bytes();
    idx.save_learned_mask(&of, &bytes).unwrap();
    let read = learned(&idx, "cam1").unwrap();
    assert_eq!(read, bytes);
    let mask = MotionMask::from_bytes(&read).unwrap();
    assert!(mask.learned(Mode::Day).is_empty());
}

/// Damage to one value, as an edit outside SQLite could leave it: the other can be read and
/// written, and a new learned state replaces a damaged one.
#[test]
fn a_damaged_value_is_a_typed_error_and_never_touches_the_other() {
    let damage = [
        ("learned", "zeroblob(49153)"),
        ("learned", "zeroblob(0)"),
        ("areas", "zeroblob(4097)"),
        ("areas", "zeroblob(0)"),
        ("areas_revision", "-1"),
    ];
    for (column, value) in damage {
        let (_f, mut idx, of) = with_camera();
        idx.save_learned_mask(&of, b"learned").unwrap();
        idx.save_mask_areas(&of, NEVER, b"areas").unwrap();
        idx.conn
            .execute_batch(&format!(
                "PRAGMA ignore_check_constraints = ON; \
                 UPDATE motion_masks SET {column} = {value}; \
                 PRAGMA ignore_check_constraints = OFF;"
            ))
            .unwrap();
        let label = format!("{column} = {value}");
        let is_named =
            |e: IndexError| matches!(e, IndexError::CorruptMaskRow { field } if field == column);
        if column == "learned" {
            assert!(is_named(idx.learned_mask(&of).unwrap_err()));
            assert_eq!(areas(&idx, "cam1"), Some((b"areas".to_vec(), 1)), "{label}");
            idx.save_mask_areas(&of, AreasRevision::new(1), b"edited")
                .unwrap();
            idx.save_learned_mask(&of, b"again").unwrap();
            assert_eq!(areas(&idx, "cam1"), Some((b"edited".to_vec(), 2)));
        } else {
            assert!(is_named(idx.mask_areas(&of).unwrap_err()));
            assert_eq!(learned(&idx, "cam1").unwrap(), b"learned", "{label}");
            idx.save_learned_mask(&of, b"again").unwrap();
            assert!(is_named(idx.mask_areas(&of).unwrap_err()));
        }
        assert_eq!(learned(&idx, "cam1").unwrap(), b"again", "{label}");
    }
}

/// A revision that does not fit its areas, or cannot go up, is damage as well.
#[test]
fn a_revision_without_areas_or_at_its_end_is_a_typed_error() {
    for change in [
        "areas_revision = 0",
        "areas = NULL",
        "areas_revision = 9223372036854775807",
    ] {
        let (_f, mut idx, of) = with_camera();
        idx.save_mask_areas(&of, NEVER, b"areas").unwrap();
        idx.conn
            .execute_batch(&format!(
                "PRAGMA ignore_check_constraints = ON; UPDATE motion_masks SET {change}; \
                 PRAGMA ignore_check_constraints = OFF;"
            ))
            .unwrap();
        let last = u64::try_from(i64::MAX).unwrap();
        let err = if change.contains("922") {
            assert_eq!(areas(&idx, "cam1").unwrap().1, last);
            idx.save_mask_areas(&of, AreasRevision::new(last), b"new")
                .unwrap_err()
        } else {
            idx.mask_areas(&of).unwrap_err()
        };
        assert!(
            matches!(
                err,
                IndexError::CorruptMaskRow {
                    field: "areas_revision"
                }
            ),
            "{change}: {err:?}"
        );
    }
}

// ---- limits -------------------------------------------------------------------------------------

#[test]
fn the_limits_are_those_of_adr_0017() {
    assert_eq!((MAX_LEARNED_BYTES, MAX_AREAS_BYTES), (49_152, 4_096));
}

#[test]
fn the_methods_refuse_an_empty_and_an_oversized_value_and_write_nothing() {
    let (_f, mut idx, of) = with_camera();
    idx.save_learned_mask(&of, &vec![1; 49_152]).unwrap();
    idx.save_mask_areas(&of, NEVER, &vec![2; 4_096]).unwrap();
    let before = generation(&idx);
    let log = trace(&mut idx);
    for bytes in [vec![], vec![3; 49_153]] {
        let err = idx.save_learned_mask(&of, &bytes).unwrap_err();
        assert!(
            matches!(err, IndexError::InvalidRecord { field: "learned" }),
            "{err:?}"
        );
    }
    for bytes in [vec![], vec![3; 4_097]] {
        let err = idx
            .save_mask_areas(&of, AreasRevision::new(1), &bytes)
            .unwrap_err();
        assert!(
            matches!(err, IndexError::InvalidRecord { field: "areas" }),
            "{err:?}"
        );
    }
    assert_eq!(drain_log(&log), (0, 0, 0), "refused before any statement");
    assert_eq!(generation(&idx), before);
    assert_eq!(learned(&idx, "cam1"), Some(vec![1; 49_152]));
    assert_eq!(areas(&idx, "cam1"), Some((vec![2; 4_096], 1)));
}

#[test]
fn the_schema_refuses_what_the_methods_refuse() {
    let (f, idx, _of) = with_camera();
    let c = raw(&f.path);
    c.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    let blob = |n: usize| Value::Blob(vec![1; n]);
    let cases = [
        ("cam1", 0, Value::Null, Value::Null, true),
        ("cam1", 0, Value::Null, blob(1), true),
        ("cam1", 0, Value::Null, blob(49_152), true),
        ("cam1", 0, Value::Null, blob(49_153), false),
        ("cam1", 0, Value::Null, blob(0), false),
        ("cam1", 0, Value::Null, Value::Text("x".into()), false),
        ("cam1", 1, blob(1), Value::Null, true),
        ("cam1", i64::MAX, blob(4_096), blob(49_152), true),
        ("cam1", 1, blob(4_097), Value::Null, false),
        ("cam1", 1, blob(0), Value::Null, false),
        ("cam1", 1, Value::Text("x".into()), Value::Null, false),
        // The revision is 0 exactly without areas, and never negative.
        ("cam1", 0, blob(1), Value::Null, false),
        ("cam1", 1, Value::Null, Value::Null, false),
        ("cam1", -1, blob(1), Value::Null, false),
        // No mask of a camera that is not registered.
        ("cam2", 0, Value::Null, blob(1), false),
    ];
    for (n, (camera, revision, areas, learned, want)) in cases.into_iter().enumerate() {
        let accepted = c
            .execute(
                "INSERT INTO motion_masks (camera_id, areas_revision, areas, learned) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![camera, revision, areas, learned],
            )
            .is_ok();
        assert_eq!(accepted, want, "case {n}");
        c.execute("DELETE FROM motion_masks", []).unwrap();
    }
    drop(idx);
}

// ---- the revision -------------------------------------------------------------------------------

#[test]
fn a_write_with_another_revision_is_refused_and_tells_the_current_one() {
    let (_f, mut idx, of) = with_camera();
    idx.save_learned_mask(&of, b"learned").unwrap();
    for current in 0..4u64 {
        let before = (generation(&idx), areas(&idx, "cam1"));
        for expected in [0, 1, 2, 3, 4, 5, u64::MAX] {
            if expected == current {
                continue;
            }
            let err = idx
                .save_mask_areas(&of, AreasRevision::new(expected), b"late")
                .unwrap_err();
            assert!(
                matches!(err, IndexError::OutdatedAreas { current: c } if c.get() == current),
                "{expected} at {current}: {err:?}"
            );
            assert!(!err.is_transient());
        }
        assert_eq!((generation(&idx), areas(&idx, "cam1")), before);
        let bytes = vec![u8::try_from(current).unwrap(); 3];
        let new = idx
            .save_mask_areas(&of, AreasRevision::new(current), &bytes)
            .unwrap();
        assert_eq!(new, AreasRevision::new(current + 1));
        assert_eq!(areas(&idx, "cam1"), Some((bytes, current + 1)));
    }
    assert_eq!(learned(&idx, "cam1").unwrap(), b"learned");
}

/// Saving what was learned is not an edit: it does not make an open editor outdated.
#[test]
fn saving_what_was_learned_keeps_the_revision() {
    let (_f, mut idx, of) = with_camera();
    let read = idx.save_mask_areas(&of, NEVER, b"areas").unwrap();
    idx.save_learned_mask(&of, b"learned").unwrap();
    idx.save_mask_areas(&of, read, b"edited").unwrap();
    assert_eq!(areas(&idx, "cam1"), Some((b"edited".to_vec(), 2)));
}

// ---- a second connection --------------------------------------------------------------------------

/// Another process wrote the areas after this one had read them.
#[test]
fn an_edit_of_another_connection_makes_the_revision_outdated() {
    let (f, mut idx, of) = with_camera();
    let read = idx.save_mask_areas(&of, NEVER, b"mine").unwrap();
    let other = raw(&f.path);
    other
        .execute(
            crate::sql::SAVE_MASK_AREAS,
            params!["cam1", 2, b"theirs".as_slice()],
        )
        .unwrap();
    let err = idx.save_mask_areas(&of, read, b"late").unwrap_err();
    assert!(
        matches!(err, IndexError::OutdatedAreas { current } if current.get() == 2),
        "{err:?}"
    );
    assert_eq!(
        idx.mask_areas(&of).unwrap(),
        Some(MaskAreas {
            bytes: b"theirs".to_vec(),
            revision: AreasRevision::new(2),
        })
    );
}

/// While another connection writes, a save reports that it was busy and the reads go on; a value
/// that is refused anyway does not wait for the lock.
#[test]
fn a_busy_index_refuses_a_save_as_transient_and_still_reads() {
    let (f, mut idx, of) = with_camera();
    idx.save_learned_mask(&of, b"learned").unwrap();
    let read = idx.save_mask_areas(&of, NEVER, b"areas").unwrap();
    let other = raw(&f.path);
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    idx.with_busy_timeout(std::time::Duration::ZERO, |idx| {
        let err = idx.save_learned_mask(&of, b"new").unwrap_err();
        assert!(matches!(
            err,
            IndexError::Busy {
                op: "save learned mask"
            }
        ));
        assert!(err.is_transient());
        let err = idx.save_mask_areas(&of, read, b"new").unwrap_err();
        assert!(matches!(
            err,
            IndexError::Busy {
                op: "save mask areas"
            }
        ));
        let err = idx.save_learned_mask(&of, b"").unwrap_err();
        assert!(matches!(err, IndexError::InvalidRecord { .. }));
        assert_eq!(learned(idx, "cam1").unwrap(), b"learned");
        assert_eq!(areas(idx, "cam1"), Some((b"areas".to_vec(), 1)));
    })
    .unwrap();
    other.execute_batch("ROLLBACK").unwrap();
    idx.save_learned_mask(&of, b"new").unwrap();
    assert_eq!(
        raw(&f.path)
            .query_row("SELECT learned FROM motion_masks", [], |r| r
                .get::<_, Vec<u8>>(0))
            .unwrap(),
        b"new"
    );
}

/// Only after a failed `COMMIT` nobody knows what is stored. Everything before it rolls the write back, also a row that
/// cannot be read (#920).
#[test]
fn only_a_failed_commit_of_the_areas_is_told_as_one() {
    let (_f, mut idx, of) = with_camera();
    let first = idx.save_mask_areas(&of, NEVER, b"one").unwrap();
    let trigger = |body: &str| {
        format!("CREATE TEMP TRIGGER fail AFTER UPDATE ON motion_masks BEGIN {body}; END;")
    };
    let run = |idx: &Index, sql: &str| idx.conn.execute_batch(sql).unwrap();

    run(&idx, &trigger("SELECT RAISE(ABORT, 'no')"));
    let before = idx.save_mask_areas(&of, first, b"two").unwrap_err();
    assert!(
        !matches!(before, IndexError::CommitFailed { .. }),
        "{before:?}"
    );
    assert_eq!(areas(&idx, "cam1"), Some((b"one".to_vec(), 1)));
    run(&idx, "DROP TRIGGER fail");

    // A deferred foreign key without its parent is refused by the COMMIT.
    run(
        &idx,
        "PRAGMA foreign_keys = ON; CREATE TEMP TABLE parent (id INTEGER PRIMARY KEY); \
         CREATE TEMP TABLE child (id INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED);",
    );
    run(&idx, &trigger("INSERT INTO child VALUES (1)"));
    let commit = idx.save_mask_areas(&of, first, b"two").unwrap_err();
    let code = Some(rusqlite::ErrorCode::ConstraintViolation);
    assert!(
        matches!(commit, IndexError::CommitFailed { code: c, .. } if c == code),
        "{commit:?}"
    );
    run(&idx, "DROP TRIGGER fail");

    // The connection can be used again.
    idx.save_mask_areas(&of, first, b"two").unwrap();
    assert_eq!(areas(&idx, "cam1"), Some((b"two".to_vec(), 2)));
}

#[test]
fn a_registration_is_known_until_the_view_is_another_one() {
    let (_f, mut idx, of) = with_camera();
    assert!(idx.is_registered(&of).unwrap());
    let _ = idx.forget_view(&cam("cam1")).unwrap();
    let new = registration(&idx, "cam1");
    assert!(!idx.is_registered(&of).unwrap());
    assert!(idx.is_registered(&new).unwrap());
    assert_ne!(new.number(), of.number());
}

/// The lock is held for one short transaction: look up the registration, write, bump, commit.
#[test]
fn a_save_is_one_transaction_of_few_statements() {
    let (_f, mut idx, of) = with_camera();
    let log = trace(&mut idx);
    idx.save_learned_mask(&of, &vec![1; 49_152]).unwrap();
    assert_eq!(drain_log(&log), (1, 0, 5));
    idx.save_mask_areas(&of, NEVER, b"areas").unwrap();
    assert_eq!(drain_log(&log), (1, 0, 5));
}

// ---- the camera goes ------------------------------------------------------------------------------

#[test]
fn removing_a_camera_removes_its_mask_in_the_same_transaction_and_no_other() {
    let (_f, mut idx, of) = with_camera();
    let other = add(&mut idx, "cam2", BASE);
    for of in [&of, &other] {
        idx.save_learned_mask(of, b"learned").unwrap();
        idx.save_mask_areas(of, NEVER, b"areas").unwrap();
    }
    let log = trace(&mut idx);
    assert!(idx.remove_camera(&cam("cam1")).unwrap());
    assert_eq!(drain_log(&log).0, 1);
    assert_eq!(rows(&idx.conn), 1);
    assert_eq!(learned(&idx, "cam2").unwrap(), b"learned");
    assert_eq!(areas(&idx, "cam2"), Some((b"areas".to_vec(), 1)));
    // Added again, it starts with nothing.
    let again = add(&mut idx, "cam1", BASE + 1);
    assert_eq!(learned(&idx, "cam1"), None);
    assert_eq!(areas(&idx, "cam1"), None);
    idx.save_mask_areas(&again, NEVER, b"new").unwrap();
}

/// A service that runs while its camera is removed, and perhaps added again under the same id,
/// must not bring the old mask back.
#[test]
fn a_registration_that_is_gone_reads_and_writes_nothing() {
    let (_f, mut idx, of) = with_camera();
    let camera = cam("cam1");
    idx.save_learned_mask(&of, b"old").unwrap();
    idx.remove_camera(&camera).unwrap();
    for is_added_again in [false, true] {
        if is_added_again {
            // In the same millisecond as before: the time does not matter.
            let new = add(&mut idx, "cam1", BASE);
            assert_ne!(new, of);
        }
        let before = generation(&idx);
        let err = idx.save_learned_mask(&of, b"old").unwrap_err();
        assert!(matches!(err, IndexError::CameraNotRegistered), "{err:?}");
        let err = idx.save_mask_areas(&of, NEVER, b"old").unwrap_err();
        assert!(matches!(err, IndexError::CameraNotRegistered), "{err:?}");
        assert!(!err.is_transient());
        let err = idx.learned_mask(&of).unwrap_err();
        assert!(matches!(err, IndexError::CameraNotRegistered), "{err:?}");
        let err = idx.mask_areas(&of).unwrap_err();
        assert!(matches!(err, IndexError::CameraNotRegistered), "{err:?}");
        assert_eq!(generation(&idx), before);
        assert_eq!(rows(&idx.conn), 0);
    }
}

fn record(model: &str, port: u16, main: &str, sub: Option<&str>) -> CameraRecord {
    super::camera_tests::record("cam1", ("acme", model), port, main, sub)
}

/// `cam1` with both streams, a learned mask and areas.
fn with_mask() -> (Fixture, Index, Registration) {
    let (f, mut idx) = open_new();
    idx.insert_camera(
        &record("c1", 554, "/main", Some("/sub")),
        &catalogue(),
        at(BASE),
    )
    .unwrap();
    let of = registration(&idx, "cam1");
    idx.save_learned_mask(&of, b"learned").unwrap();
    idx.save_mask_areas(&of, NEVER, b"areas").unwrap();
    (f, idx, of)
}

#[test]
fn a_changed_camera_keeps_its_mask_and_its_registration() {
    let (_f, mut idx, of) = with_mask();
    let changes = [
        record("c1", 554, "/main", Some("/sub")),
        record("c2", 554, "/main", Some("/sub")),
        record("c2", 554, "/main", Some("/sub")).with_allow_basic_auth(true),
    ];
    for (n, change) in changes.iter().enumerate() {
        let fate = idx
            .upsert_camera(change, &catalogue(), at(BASE + 5))
            .unwrap();
        assert_eq!(fate, MaskFate::Kept, "{n}");
        let stored = idx.get_camera(&cam("cam1"), &catalogue()).unwrap().unwrap();
        assert_eq!(stored.record(), change, "{n}");
        assert_eq!(stored.registration(), of, "{n}");
    }
    idx.set_camera_basic_auth(&cam("cam1"), false, at(BASE + 6))
        .unwrap();
    assert_eq!(registration(&idx, "cam1"), of);
    assert_eq!(learned(&idx, "cam1").unwrap(), b"learned");
    assert_eq!(areas(&idx, "cam1"), Some((b"areas".to_vec(), 1)));
    idx.save_learned_mask(&of, b"more").unwrap();
}

/// Another port or path can be another view (a channel of a recorder), so the old mask would hide
/// what happens there.
#[test]
fn another_port_or_path_drops_the_mask_and_ends_the_registration() {
    for change in [
        record("c1", 555, "/main", Some("/sub")),
        record("c1", 554, "/main2", Some("/sub")),
        record("c1", 554, "/main", Some("/sub2")),
        record("c1", 554, "/main", None),
        record("c1", 554, "/Main", Some("/sub")),
    ] {
        let (_f, mut idx, of) = with_mask();
        let other = add(&mut idx, "cam2", BASE);
        idx.save_learned_mask(&other, b"other").unwrap();
        idx.insert(&rec("cam1", BASE, 1000, 5, 1), Tier::Hot)
            .unwrap();
        let log = trace(&mut idx);
        let fate = idx
            .upsert_camera(&change, &catalogue(), at(BASE + 5))
            .unwrap();
        assert_eq!(drain_log(&log).0, 1, "one transaction");
        assert_eq!(fate, MaskFate::Dropped, "{change:?}");
        assert_view_is_new(&mut idx, &of);
        let stored = idx.get_camera(&cam("cam1"), &catalogue()).unwrap().unwrap();
        assert_eq!(stored.record(), &change);
        assert_eq!(stored.created_at(), at(BASE), "it is still that camera");
        assert_eq!(learned(&idx, "cam2").unwrap(), b"other");
        assert_eq!(registration(&idx, "cam2"), other);
        // A second change has no mask to drop, but the registration changes again.
        let of = registration(&idx, "cam1");
        let back = record("c1", 554, "/main", Some("/sub"));
        let fate = idx
            .upsert_camera(&back, &catalogue(), at(BASE + 6))
            .unwrap();
        assert_eq!(fate, MaskFate::Kept);
        assert_ne!(registration(&idx, "cam1"), of);
    }
}

/// From a camera without a sub stream to one with it.
#[test]
fn a_new_sub_stream_drops_the_mask() {
    let (_f, mut idx) = open_new();
    let without = record("c1", 554, "/main", None);
    idx.insert_camera(&without, &catalogue(), at(BASE)).unwrap();
    let of = registration(&idx, "cam1");
    idx.save_learned_mask(&of, b"learned").unwrap();
    for (change, want) in [
        (without, MaskFate::Kept),
        (record("c1", 554, "/main", Some("/sub")), MaskFate::Dropped),
    ] {
        let fate = idx.upsert_camera(&change, &catalogue(), at(BASE)).unwrap();
        assert_eq!(fate, want, "{change:?}");
    }
    assert_view_is_new(&mut idx, &of);
}

/// The mask is gone and the service with the old registration `of` cannot bring it back; the
/// recordings of `cam1`, if any, stay.
fn assert_view_is_new(idx: &mut Index, of: &Registration) {
    assert_ne!(registration(idx, "cam1"), *of);
    assert_eq!(learned(idx, "cam1"), None);
    assert_eq!(areas(idx, "cam1"), None);
    let late = idx.save_learned_mask(of, b"old view").unwrap_err();
    assert!(matches!(late, IndexError::CameraNotRegistered), "{late:?}");
    let late = idx.save_mask_areas(of, NEVER, b"old areas").unwrap_err();
    assert!(matches!(late, IndexError::CameraNotRegistered), "{late:?}");
    let old = idx.mask_areas(of).unwrap_err();
    assert!(matches!(old, IndexError::CameraNotRegistered), "{old:?}");
    assert_eq!(learned(idx, "cam1"), None);
}

/// The caller says that the host is another one.
#[test]
fn a_forgotten_view_loses_its_mask_and_its_registration_and_nothing_else() {
    let (_f, mut idx, of) = with_mask();
    idx.insert(&rec("cam1", BASE, 1000, 5, 1), Tier::Hot)
        .unwrap();
    let before = idx.get_camera(&cam("cam1"), &catalogue()).unwrap().unwrap();
    assert_eq!(idx.forget_view(&cam("cam1")).unwrap(), MaskFate::Dropped);
    assert_view_is_new(&mut idx, &of);
    let after = idx.get_camera(&cam("cam1"), &catalogue()).unwrap().unwrap();
    assert_eq!(after.record(), before.record());
    assert_eq!(after.created_at(), before.created_at());
    assert_eq!(after.updated_at(), before.updated_at());
    let segments: i64 = idx
        .conn
        .query_row("SELECT count(*) FROM segments", [], |r| r.get(0))
        .unwrap();
    assert_eq!(segments, 1);
    // Again: no mask to drop, but another registration.
    let of = registration(&idx, "cam1");
    assert_eq!(idx.forget_view(&cam("cam1")).unwrap(), MaskFate::Kept);
    assert_ne!(registration(&idx, "cam1"), of);
    // A camera that is not there.
    let written = generation(&idx);
    assert_eq!(idx.forget_view(&cam("cam2")).unwrap(), MaskFate::Kept);
    assert_eq!(generation(&idx), written);
}

/// The way out of a damaged revision, which no save repairs.
#[test]
fn a_forgotten_view_repairs_a_damaged_revision() {
    let (_f, mut idx, of) = with_mask();
    idx.conn
        .execute_batch(
            "PRAGMA ignore_check_constraints = ON; UPDATE motion_masks SET areas_revision = -1; \
             PRAGMA ignore_check_constraints = OFF;",
        )
        .unwrap();
    let err = idx.save_mask_areas(&of, NEVER, b"new").unwrap_err();
    assert!(
        matches!(
            err,
            IndexError::CorruptMaskRow {
                field: "areas_revision"
            }
        ),
        "{err:?}"
    );
    idx.forget_view(&cam("cam1")).unwrap();
    let of = registration(&idx, "cam1");
    assert_eq!(idx.save_mask_areas(&of, NEVER, b"new").unwrap().get(), 1);
}

/// A tool that does not enforce foreign keys deleted the camera and left the mask. Both ways to
/// register a camera clear it.
#[test]
fn a_new_camera_never_gets_a_mask_that_was_left_behind() {
    for is_upsert in [false, true] {
        let (_f, mut idx, _of) = with_mask();
        idx.conn
            .execute_batch(
                "PRAGMA foreign_keys = OFF; DELETE FROM cameras; PRAGMA foreign_keys = ON;",
            )
            .unwrap();
        assert_eq!(rows(&idx.conn), 1);
        if is_upsert {
            idx.upsert_camera(&simple("cam1"), &catalogue(), at(BASE))
                .unwrap();
        } else {
            add(&mut idx, "cam1", BASE);
        }
        assert_eq!(rows(&idx.conn), 0);
    }
}

/// What ADR 0017 says about a damaged value at the start: the index opens and only the value is
/// refused, both with and without a log next to the file.
#[test]
fn an_index_with_a_value_out_of_bounds_opens_with_and_without_a_log() {
    for has_log in [false, true] {
        let (f, idx, _of) = with_mask();
        drop(idx);
        let c = raw(&f.path);
        c.execute_batch(
            "PRAGMA ignore_check_constraints = ON; UPDATE motion_masks SET learned = zeroblob(49153);",
        )
        .unwrap();
        // While a connection is open the log stays.
        let c = has_log.then_some(c);
        assert_eq!(snapshot(f.dir.path()).contains_key("index.db-wal"), has_log);
        let idx = Index::open(&f.path).unwrap_or_else(|e| panic!("log {has_log}: {e:?}"));
        let of = registration(&idx, "cam1");
        let err = idx.learned_mask(&of).unwrap_err();
        assert!(matches!(
            err,
            IndexError::CorruptMaskRow { field: "learned" }
        ));
        drop(c);
    }
}

#[test]
fn the_messages_name_the_fault_and_no_camera() {
    let of = AreasRevision::new(7);
    for (error, text) in [
        (
            IndexError::CameraNotRegistered,
            "the camera was removed or changed since; its motion mask was not read or written",
        ),
        (
            IndexError::OutdatedAreas { current: of },
            "the mask areas have changed since they were read (now revision 7)",
        ),
        (
            IndexError::CorruptMaskRow { field: "learned" },
            "stored motion mask is invalid: learned",
        ),
    ] {
        assert_eq!(error.to_string(), text);
        assert!(!error.is_transient());
    }
}
