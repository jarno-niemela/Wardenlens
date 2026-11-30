-- Migration 5 (ADR 0007 section 8; ticket #312). Append-only: never edit a released migration.
-- Events: one row per contiguous period of one kind of activity on one camera. No foreign key, so
-- removing a camera keeps its history. Codes are append-only: `kind` 1 to 8 (core's
-- `EventKind::event_code`), `sources` the bitmask of `EventSource::source_bit`, `end_reason` 1 to 5
-- (`EndReason::code`). The 3,600,000 ms bound is the top of the `events.max_open_secs` range.
CREATE TABLE events (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  camera_id     TEXT    NOT NULL CHECK (length(camera_id) BETWEEN 1 AND 32),
  kind          INTEGER NOT NULL CHECK (kind BETWEEN 1 AND 8),
  sources       INTEGER NOT NULL CHECK (sources BETWEEN 1 AND 15),
  started_at_ms INTEGER NOT NULL CHECK (started_at_ms BETWEEN 946684800000 AND 4102444799999),
  ended_at_ms   INTEGER,
  end_reason    INTEGER CHECK (end_reason IS NULL OR end_reason BETWEEN 1 AND 5),
  updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms BETWEEN started_at_ms AND 4102444799999),
  CHECK ((ended_at_ms IS NULL) = (end_reason IS NULL)),
  CHECK (ended_at_ms IS NULL OR ended_at_ms - started_at_ms BETWEEN 0 AND 3600000)
) STRICT;
CREATE INDEX events_camera_start ON events (camera_id, started_at_ms, id);
CREATE INDEX events_start        ON events (started_at_ms, id);
CREATE INDEX events_open         ON events (camera_id) WHERE ended_at_ms IS NULL;

-- Maintained per-camera counts (derived data, repaired at start-up by `Index::repair_event_counts`).
-- Open rows count too. The delete trigger saturates at 0, so the CHECK can never fail a DELETE.
CREATE TABLE event_counts (camera_id TEXT PRIMARY KEY, n INTEGER NOT NULL CHECK (n >= 0)) STRICT, WITHOUT ROWID;
INSERT INTO event_counts SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id;
CREATE TRIGGER events_count_ins AFTER INSERT ON events BEGIN
  INSERT INTO event_counts (camera_id, n) VALUES (new.camera_id, 1) ON CONFLICT(camera_id) DO UPDATE SET n = n + 1; END;
CREATE TRIGGER events_count_del AFTER DELETE ON events BEGIN
  UPDATE event_counts SET n = MAX(n - 1, 0) WHERE camera_id = old.camera_id; END;
PRAGMA user_version = 5;
