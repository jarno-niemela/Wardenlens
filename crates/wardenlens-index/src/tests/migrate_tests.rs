//! Migrations: from empty, step by step, too new, and interrupted at every statement.

use rusqlite::Connection;
use wardenlens_core::storage::{SegmentIndex, Tier};

use super::*;
use crate::error::IndexError;
use crate::migrate::{self, MIGRATIONS, Migration};

/// The real migrations followed by one synthetic step.
fn with_real(extra: Migration) -> Vec<Migration> {
    let mut v = MIGRATIONS.to_vec();
    v.push(extra);
    v
}

/// Synthetic steps on top of the real migrations 1 to 11.
const S12: Migration = Migration {
    version: 12,
    sql: "ALTER TABLE segments ADD COLUMN note TEXT; CREATE TABLE extra (x INTEGER); \
          INSERT INTO extra VALUES (1); PRAGMA user_version = 12;",
};
const S13: Migration = Migration {
    version: 13,
    sql: "CREATE TABLE fifth (y INTEGER); PRAGMA user_version = 13;",
};

fn version(c: &Connection) -> i64 {
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

fn schema(c: &Connection) -> Vec<(String, String)> {
    let mut s = c
        .prepare("SELECT type, name FROM sqlite_master ORDER BY 1, 2")
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn migrations_are_numbered_1_to_n_and_each_script_sets_its_own_version() {
    for (i, m) in MIGRATIONS.iter().enumerate() {
        assert_eq!(m.version, i64::try_from(i + 1).unwrap());
        assert!(
            m.sql
                .contains(&format!("PRAGMA user_version = {};", m.version))
        );
    }
}

#[test]
fn empty_database_migrates_from_zero() {
    let (f, idx) = open_new();
    assert_eq!(version(&idx.conn), 11);
    let names: Vec<_> = schema(&idx.conn).into_iter().map(|(_, n)| n).collect();
    for want in [
        "segments",
        "segments_camera_start",
        "segments_tier_end",
        "cameras",
        "api_tokens",
        "users",
        "sessions",
        "sessions_user",
        "auth_keys",
        "auth_generation",
        "motion_masks",
    ] {
        assert!(names.iter().any(|n| n == want), "{want}");
    }
    assert!(!names.iter().any(|n| n == "schema_version"));
    drop(idx);
    assert_eq!(version(&raw(&f.path)), 11);
}

#[test]
fn older_database_migrates_step_by_step_keeping_its_rows() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    idx.insert(&rec("cam1", BASE, 1000, 5, 1), Tier::Hot)
        .unwrap();
    drop(idx);
    let mut v13 = MIGRATIONS.to_vec();
    v13.extend([S12, S13]);
    let idx = Index::open_with(&f.path, &v13, || {}).unwrap();
    assert_eq!(version(&idx.conn), 13);
    let rows: i64 = idx
        .conn
        .query_row("SELECT count(*) FROM segments", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
    let extra: i64 = idx
        .conn
        .query_row("SELECT x FROM extra", [], |r| r.get(0))
        .unwrap();
    assert_eq!(extra, 1);
}

#[test]
fn a_failing_step_rolls_back_alone_and_the_older_version_stays_usable() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    let bad = Migration {
        version: 12,
        sql: "CREATE TABLE half (x); SELECT * FROM nope; PRAGMA user_version = 12;",
    };
    let err = Index::open_with(&f.path, &with_real(bad), || {}).unwrap_err();
    assert!(
        matches!(err, IndexError::Migration { version: 12, .. }),
        "{err:?}"
    );
    let mut idx = Index::open(&f.path).unwrap();
    assert_eq!(version(&idx.conn), 11);
    assert!(!schema(&idx.conn).iter().any(|(_, n)| n == "half"));
    idx.insert(&rec("cam1", BASE, 1000, 5, 1), Tier::Hot)
        .unwrap();
}

#[test]
fn step_one_commits_even_when_step_two_fails() {
    let f = fixture();
    let bad = Migration {
        version: 2,
        sql: "SELECT * FROM nope;",
    };
    let err = Index::open_with(&f.path, &[MIGRATIONS[0], bad], || {}).unwrap_err();
    assert!(matches!(err, IndexError::Migration { version: 2, .. }));
    assert_eq!(version(&raw(&f.path)), 1);
}

#[test]
fn a_script_that_forgets_its_version_is_rolled_back() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    let lazy = Migration {
        version: 12,
        sql: "CREATE TABLE lazy (x);",
    };
    let err = Index::open_with(&f.path, &with_real(lazy), || {}).unwrap_err();
    assert!(
        matches!(err, IndexError::MigrationDidNotAdvance { version: 12 }),
        "{err:?}"
    );
    let c = raw(&f.path);
    assert_eq!(version(&c), 11);
    assert!(!schema(&c).iter().any(|(_, n)| n == "lazy"));
}

#[test]
fn newer_version_is_a_typed_error_and_the_file_is_untouched() {
    for newer in [12_i64, 13, 1_000_000, i64::from(i32::MAX)] {
        let f = fixture();
        drop(Index::open(&f.path).unwrap());
        raw(&f.path)
            .execute_batch(&format!("PRAGMA user_version = {newer};"))
            .unwrap();
        let before = snapshot(f.dir.path());
        let err = Index::open(&f.path).unwrap_err();
        assert!(
            matches!(err, IndexError::SchemaTooNew { found, supported: 11 } if found == newer),
            "{err:?}"
        );
        assert_eq!(before, snapshot(f.dir.path()), "version {newer}");
    }
}

#[test]
fn negative_version_is_refused_untouched() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    raw(&f.path)
        .execute_batch("PRAGMA user_version = -5;")
        .unwrap();
    let before = snapshot(f.dir.path());
    assert!(matches!(
        Index::open(&f.path).unwrap_err(),
        IndexError::InvalidSchemaVersion { found: -5 }
    ));
    assert_eq!(before, snapshot(f.dir.path()));
}

/// The statements of a script, split on `;` (the scripts here hold no `;` inside strings). A
/// `CREATE TRIGGER` body holds `;`, so a trigger statement ends at its `END`.
fn statements(sql: &str) -> Vec<String> {
    let text = sql
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = Vec::new();
    let mut pending = String::new();
    for piece in text.split(';') {
        if !pending.is_empty() {
            pending.push(';');
        }
        pending.push_str(piece);
        let t = pending.trim();
        let in_trigger = t.starts_with("CREATE TRIGGER") && !t.ends_with("END");
        if !in_trigger {
            if !t.is_empty() {
                out.push(format!("{t};"));
            }
            pending.clear();
        }
    }
    out
}

/// Crash image: copy main and -wal while the migration transaction is open after `k` statements.
/// The copy is what a power cut would leave; it must open at the old version, usable.
#[test]
fn a_crash_after_any_statement_of_a_migration_leaves_the_old_version_usable() {
    // Migrations 1 to 11 from empty (real); migration 12 (synthetic) on top, with a real row.
    let mut m = MIGRATIONS.to_vec();
    m.push(S12);
    for step in m.iter().copied() {
        let base = &m[..usize::try_from(step.version - 1).unwrap()];
        let label = step.version;
        let stmts = statements(step.sql);
        // Migration 11 only raises the version.
        assert!(stmts.len() >= if label == 11 { 1 } else { 2 }, "{label}");
        for k in 0..=stmts.len() {
            let src = fixture();
            let old_version = i64::try_from(base.len()).unwrap();
            let mut idx = Index::open_with(&src.path, base, || {}).unwrap();
            if !base.is_empty() {
                idx.insert(&rec("cam1", BASE, 1000, 5, 1), Tier::Hot)
                    .unwrap();
            }
            drop(idx);
            let mut c = raw(&src.path);
            let tx = c
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            for s in stmts.iter().take(k) {
                tx.execute_batch(s).unwrap();
            }
            // Snapshot with the transaction still open: what the disk holds at the crash.
            let dst = fixture();
            for suffix in ["", "-wal"] {
                let mut from = src.path.as_os_str().to_owned();
                from.push(suffix);
                let mut to = dst.path.as_os_str().to_owned();
                to.push(suffix);
                if std::path::Path::new(&from).exists() {
                    std::fs::copy(&from, &to).unwrap();
                    chmod(std::path::Path::new(&to), 0o600);
                }
            }
            drop(tx);
            drop(c);
            let probe = Connection::open(&dst.path).unwrap();
            // Opened as the crashed process would restart: old version, intact schema.
            assert_eq!(version(&probe), old_version, "m{label} k={k}");
            drop(probe);
            let mut idx = Index::open_with(&dst.path, &m[..=base.len()], || {}).unwrap();
            assert_eq!(version(&idx.conn), step.version, "m{label} k={k}");
            idx.insert(&rec("cam1", BASE + 60_000, 1000, 5, 1), Tier::Hot)
                .unwrap();
        }
    }
}

/// A failure injected after `k` statements: the transaction rolls back to the exact old schema.
#[test]
fn a_failure_after_any_statement_rolls_back_to_the_exact_old_schema() {
    let mut all = MIGRATIONS.to_vec();
    all.push(S12);
    for step in all.iter().copied() {
        let stmts = statements(step.sql);
        let base: Vec<Migration> = all[..usize::try_from(step.version - 1).unwrap()].to_vec();
        for k in 0..stmts.len() {
            let f = fixture();
            drop(Index::open_with(&f.path, &base, || {}).unwrap());
            let before = schema(&raw(&f.path));
            let mut script: String = stmts.iter().take(k).cloned().collect::<Vec<_>>().join("\n");
            script.push_str("\nSELECT * FROM table_that_does_not_exist;");
            let leaked: &'static str = Box::leak(script.into_boxed_str());
            let mut migs = base.clone();
            migs.push(Migration {
                version: step.version,
                sql: leaked,
            });
            let err = Index::open_with(&f.path, &migs, || {}).unwrap_err();
            assert!(matches!(err, IndexError::Migration { .. }), "k={k} {err:?}");
            let c = raw(&f.path);
            assert_eq!(schema(&c), before, "v{} k={k}", step.version);
            assert_eq!(version(&c), step.version - 1);
        }
    }
}

/// A migration script that ends its own transaction is refused with that cause, not a bare
/// `Migration { code: None }`.
#[test]
fn a_migration_that_ends_its_transaction_keeps_the_cause() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    for (sql, rollback) in [
        (
            "CREATE TABLE half (x); COMMIT; PRAGMA user_version = 12;",
            false,
        ),
        (
            "CREATE TABLE half (x); ROLLBACK; PRAGMA user_version = 12;",
            false,
        ),
    ] {
        let _ = rollback;
        let bad = Migration { version: 12, sql };
        let err = Index::open_with(&f.path, &with_real(bad), || {}).unwrap_err();
        assert!(
            matches!(err, IndexError::NotADataWrite { op: "migrate" }),
            "{sql}: {err:?}"
        );
    }
}

/// A migration whose trigger ends the transaction (`RAISE(ROLLBACK)`) is `TransactionEnded`, and
/// the older version stays usable.
#[test]
fn a_migration_trigger_that_rolls_back_is_a_transaction_ended_error() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    let bad = Migration {
        version: 12,
        sql: "CREATE TRIGGER adv_t BEFORE INSERT ON segments BEGIN SELECT RAISE(ROLLBACK, 'x'); END; \
              INSERT INTO segments (camera_id, started_at_ms, duration_ms, ended_at_ms, bytes, \
              frame_count, tier) VALUES ('c', 1700000000000, 1000, 1700000001000, 1, 1, 0); \
              PRAGMA user_version = 12;",
    };
    let err = Index::open_with(&f.path, &with_real(bad), || {}).unwrap_err();
    assert!(
        matches!(err, IndexError::TransactionEnded { op: "migrate" }),
        "{err:?}"
    );
    let idx = Index::open(&f.path).unwrap();
    assert_eq!(version(&idx.conn), 11);
}

// ---- rows that break a CHECK (#848) ----

/// Rows that a tool wrote without the CHECKs, by the version that made their table.
const ODD: [(usize, &str); 5] = [
    (
        1,
        "INSERT INTO segments (camera_id, started_at_ms, duration_ms, ended_at_ms, bytes, frame_count, tier) \
         VALUES ('fine', 1700000000000, 1000, 1700000001000, 5, 1, 9)",
    ),
    (
        2,
        "INSERT INTO cameras (id, model, rtsp_port, main_path, created_at_ms, updated_at_ms) \
         VALUES ('fine', 'acme/c1', 554, '/main', 1700000000000, 1700000000000), \
                ('long', 'acme/' || hex(zeroblob(31)), 554, '/main', 1700000000000, 1700000000000), \
                ('port', 'acme/c1', 0, '/main', 1700000000000, 1700000000000)",
    ),
    (
        4,
        "UPDATE cameras SET allow_basic_auth = 7 WHERE id = 'port'",
    ),
    (
        5,
        "INSERT INTO events (camera_id, kind, sources, started_at_ms, updated_at_ms) \
         VALUES ('fine', 99, 1, 1700000000000, 1700000000000)",
    ),
    (7, "UPDATE events SET verdict = 99"),
];

/// What SQLite finds wrong with the rows, their CHECKs included.
fn damage(c: &Connection) -> Vec<String> {
    let mut s = c.prepare("PRAGMA integrity_check").unwrap();
    let rows = s.query_map([], |r| r.get(0)).unwrap();
    let mut found: Vec<String> = rows.map(Result::unwrap).collect();
    found.sort();
    found
}

/// The CHECKs hold for a normal write: an odd value is refused, and so is not stored.
fn assert_checks_hold(c: &Connection, when: &str) {
    let write =
        "INSERT INTO api_tokens (id, digest, name, created_at_ms) VALUES ('x', x'00', 'n', 1)";
    let e = c.execute(write, []).unwrap_err();
    assert!(e.to_string().contains("CHECK constraint"), "{when}: {e}");
}

/// An update from every version neither stops at an odd row, nor repairs it, nor adds to the damage.
#[test]
fn an_update_takes_odd_rows_and_leaves_them_as_odd_as_they_were() {
    for from in 1..MIGRATIONS.len() {
        let f = fixture();
        drop(Index::open_with(&f.path, &MIGRATIONS[..from], || {}).unwrap());
        let before = {
            let c = raw(&f.path);
            c.execute_batch("PRAGMA ignore_check_constraints = ON")
                .unwrap();
            for (_, sql) in ODD.iter().filter(|(since, _)| *since <= from) {
                c.execute_batch(sql).unwrap();
            }
            c.execute_batch("PRAGMA ignore_check_constraints = OFF")
                .unwrap();
            damage(&c)
        };
        assert!(before[0].contains("CHECK"), "{from}: {before:?}");
        let idx = Index::open(&f.path).unwrap_or_else(|e| panic!("from {from}: {e:?}"));
        assert_eq!(version(&idx.conn), 11);
        assert_checks_hold(&idx.conn, "after the update");
        assert_eq!(damage(&idx.conn), before, "from {from}");
        if from >= 2 {
            let odd: (i64, i64) = idx
                .conn
                .query_row(
                    "SELECT (SELECT length(model) FROM cameras WHERE id = 'long'), rtsp_port \
                     FROM cameras WHERE id = 'port'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(odd, (67, 0));
        }
    }
}

/// The CHECKs are off while the scripts run, so a script that copies rows would carry an odd one into
/// a new table without a word. None does: the one `SELECT` reads a table that its own script has just
/// created. A later script that rebuilds a table has to look at the rows itself.
#[test]
fn no_script_copies_stored_rows() {
    let mut selects = Vec::new();
    for m in MIGRATIONS {
        let code: Vec<&str> = m
            .sql
            .lines()
            .map(|l| l.split("--").next().unwrap())
            .collect();
        for s in code.join(" ").split(';') {
            if s.to_ascii_uppercase().contains("SELECT") {
                selects.push((m.version, s.trim().to_owned()));
            }
        }
    }
    let counts =
        "INSERT INTO event_counts SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id";
    assert_eq!(selects, [(5, counts.to_owned())]);
    let made = MIGRATIONS[4].sql.find("CREATE TABLE events (").unwrap();
    assert!(made < MIGRATIONS[4].sql.find(counts).unwrap());
}

/// The CHECKs are back on every way out of the runner.
#[test]
fn the_checks_hold_again_after_the_migrations_however_they_end() {
    let (_f, mut idx) = open_new();
    assert_checks_hold(&idx.conn, "a new index");
    let step = |version, sql| with_real(Migration { version, sql });
    let ends: [(&str, Vec<Migration>, bool); 5] = [
        ("nothing to do", MIGRATIONS.to_vec(), true),
        ("newer than known", MIGRATIONS[..3].to_vec(), false),
        ("a bad script", step(12, "SELECT * FROM nope;"), false),
        ("no new version", step(12, "CREATE TABLE lazy (x);"), false),
        ("a step", step(12, S12.sql), true),
    ];
    for (when, migrations, is_ok) in ends {
        let end = migrate::run(&mut idx.conn, &migrations);
        assert_eq!(end.is_ok(), is_ok, "{when}: {end:?}");
        assert!(idx.conn.is_autocommit(), "{when}");
        assert_checks_hold(&idx.conn, when);
    }
}

/// An unknown motion setting does not stop the next version that adds a column to `cameras`.
#[test]
fn a_later_step_takes_an_unknown_setting_too() {
    let next = with_real(Migration {
        version: 12,
        sql: "ALTER TABLE cameras ADD COLUMN later INTEGER NOT NULL DEFAULT 0 CHECK (later < 5); \
              PRAGMA user_version = 12;",
    });
    for name in [
        "motion_detect",
        "motion_method",
        "motion_sensitivity",
        "motion_device",
    ] {
        let (f, mut idx) = open_new();
        idx.insert_camera(&camera_tests::simple("cam1"), &[], camera_tests::at(BASE))
            .unwrap();
        idx.conn
            .execute_batch(&format!(
                "PRAGMA ignore_check_constraints = ON; UPDATE cameras SET {name} = 'vibe';"
            ))
            .unwrap();
        drop(idx);
        let idx = Index::open_with(&f.path, &next, || {}).unwrap();
        let stored = idx.motion_settings(&cam("cam1")).unwrap().unwrap();
        assert_eq!(stored.unknown, [name]);
    }
}
