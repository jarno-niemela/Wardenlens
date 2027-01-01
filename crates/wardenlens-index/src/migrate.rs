//! `PRAGMA user_version` migrations (ADR 0005 section 5): an ordered list of scripts compiled in
//! with `include_str!`. Each script ends with its own `PRAGMA user_version = <n>;`, so the version
//! can never drift from the DDL, and the runner verifies that it did.

use crate::sql::Db;

use crate::error::IndexError;
use crate::sql;

/// One migration step.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Migration {
    /// The `user_version` after the script ran. Versions are 1, 2, 3, ... without gaps.
    pub(crate) version: i64,
    /// The script, ending with `PRAGMA user_version = <version>;`.
    pub(crate) sql: &'static str,
}

/// All migrations of this build. Append-only.
pub(crate) const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: include_str!("../migrations/001_segments.sql"),
    },
    Migration {
        version: 2,
        sql: include_str!("../migrations/002_cameras.sql"),
    },
    Migration {
        version: 3,
        sql: include_str!("../migrations/003_api_tokens.sql"),
    },
    Migration {
        version: 4,
        sql: include_str!("../migrations/004_camera_basic_auth.sql"),
    },
    Migration {
        version: 5,
        sql: include_str!("../migrations/005_events.sql"),
    },
    Migration {
        version: 6,
        sql: include_str!("../migrations/006_users_sessions.sql"),
    },
    Migration {
        version: 7,
        sql: include_str!("../migrations/007_event_verdicts.sql"),
    },
    Migration {
        version: 8,
        sql: include_str!("../migrations/008_motion_masks.sql"),
    },
    Migration {
        version: 9,
        sql: include_str!("../migrations/009_motion_settings.sql"),
    },
    Migration {
        version: 10,
        sql: include_str!("../migrations/010_must_change_password.sql"),
    },
    Migration {
        version: 11,
        sql: include_str!("../migrations/011_reason_not_watched.sql"),
    },
];

/// The newest version `migrations` reaches.
pub(crate) fn latest(migrations: &[Migration]) -> i64 {
    migrations.last().map_or(0, |m| m.version)
}

/// Reads `user_version`; a negative value is refused.
pub(crate) fn user_version(conn: &Db) -> Result<i64, IndexError> {
    let v: i64 = sql::query_row(conn, sql::USER_VERSION, [], |r| r.get(0))
        .map_err(IndexError::sqlite("read schema version"))?;
    if v < 0 {
        return Err(IndexError::InvalidSchemaVersion { found: v });
    }
    Ok(v)
}

/// Refuses a stored version newer than `migrations` reach.
pub(crate) fn check_not_newer(found: i64, migrations: &[Migration]) -> Result<(), IndexError> {
    let supported = latest(migrations);
    if found > supported {
        return Err(IndexError::SchemaTooNew { found, supported });
    }
    Ok(())
}

/// Runs every script above the stored version, one write transaction (`BEGIN IMMEDIATE`, the
/// script, the generation bump, `COMMIT`; see `sql::write_tx`) per script. The version is read
/// again inside the transaction, so a competing process that migrated first is noticed. A failure
/// rolls the failing step back and leaves earlier steps committed.
///
/// The CHECKs are off while the scripts run and on again however they end. `ALTER TABLE ... ADD
/// COLUMN` tests every CHECK of every row of the table, so one odd row, which the reads take or which
/// costs its own camera only, would stop the update and with it the recording of all cameras. Such a
/// row is as odd afterwards as it was. **So a script that copies or computes stored values has to
/// test them itself** (a test shows that none copies rows yet).
pub(crate) fn run(conn: &mut Db, migrations: &[Migration]) -> Result<(), IndexError> {
    sql::execute_unversioned(conn, sql::CHECKS_OFF).map_err(IndexError::sqlite("checks off"))?;
    let done = run_steps(conn, migrations);
    let restored =
        sql::execute_unversioned(conn, sql::CHECKS_ON).map_err(IndexError::sqlite("checks on"));
    done.and(restored)
}

fn run_steps(conn: &mut Db, migrations: &[Migration]) -> Result<(), IndexError> {
    for m in migrations {
        sql::write_tx_opt(conn, "migrate", |w| {
            let stored = user_version(w.read_conn())?;
            check_not_newer(stored, migrations)?;
            if stored >= m.version {
                return Ok(None);
            }
            w.write_batch(m.sql).map_err(|e| {
                // A refusal by the write wrapper keeps its own cause (not a SQLite code).
                if sql::is_not_a_data_write(&e) || sql::is_transaction_ended(&e) {
                    IndexError::sqlite("migrate")(e)
                } else {
                    IndexError::Migration {
                        version: m.version,
                        code: e.sqlite_error_code(),
                    }
                }
            })?;
            if user_version(w.read_conn())? != m.version {
                return Err(IndexError::MigrationDidNotAdvance { version: m.version });
            }
            Ok(Some(()))
        })?;
    }
    Ok(())
}

/// One `sqlite_master` row: `(type, name, tbl_name, sql)`.
pub(crate) type SchemaRow = (String, String, String, Option<String>);

/// Reads every `sqlite_master` row of `conn`, sorted.
pub(crate) fn schema_rows(conn: &Db) -> rusqlite::Result<Vec<SchemaRow>> {
    let mut stmt = sql::prepare(conn, sql::SCHEMA_ROWS)?;
    let mut rows: Vec<SchemaRow> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    rows.sort();
    Ok(rows)
}

/// The schema a database at `version` must have, built by running the creation bootstrap and then
/// the compiled-in scripts up to `version` on an empty in-memory database. Nothing about it is hand-listed, so it cannot drift
/// from the migrations.
pub(crate) fn reference_schema(
    migrations: &[Migration],
    version: i64,
) -> Result<Vec<SchemaRow>, IndexError> {
    let conn = Db::new(
        rusqlite::Connection::open_in_memory().map_err(IndexError::sqlite("reference schema"))?,
    );
    sql::execute_unversioned(&conn, sql::BOOTSTRAP)
        .map_err(IndexError::sqlite("reference schema"))?;
    for m in migrations.iter().filter(|m| m.version <= version) {
        sql::execute_unversioned(&conn, m.sql).map_err(|e| IndexError::Migration {
            version: m.version,
            code: e.sqlite_error_code(),
        })?;
    }
    schema_rows(&conn).map_err(IndexError::sqlite("reference schema"))
}
