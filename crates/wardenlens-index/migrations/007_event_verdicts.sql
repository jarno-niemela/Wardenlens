-- Migration 7 (ADR 0017 section 6; ticket #819). Append-only: never edit a released migration.
-- The verdict on an event (core's `Verdict::code`) and why it was filtered (`FilterReason::code`).
-- Rows from before get verdict 0, "no judgement", which is shown. Adding the columns rewrites no
-- row; the CHECKs and the two indexes read the table once each. A reason is stored exactly for
-- verdict 3; its range leaves room, because widening a CHECK later would rebuild the table.
ALTER TABLE events ADD COLUMN verdict INTEGER NOT NULL DEFAULT 0
  CHECK (verdict BETWEEN 0 AND 3 AND (verdict = 0 OR kind = 1));
ALTER TABLE events ADD COLUMN filter_reason INTEGER
  CHECK ((filter_reason IS NOT NULL) = (verdict = 3) AND (filter_reason IS NULL OR filter_reason BETWEEN 1 AND 15));
CREATE INDEX events_filtered ON events (camera_id, started_at_ms, id) WHERE verdict = 3;
CREATE INDEX events_pending  ON events (id) WHERE verdict = 1;
PRAGMA user_version = 7;
