-- Migration 9 (ADR 0019 section 6; ticket #848). Append-only: never edit a released migration. How
-- motion is detected in the video of a camera. Every existing camera gets the defaults of the ADR.
-- The names are those of core (`motion::Setting`); a test compares both lists. A value whose method
-- is not built yet is stored too, so a choice survives an update of the program.
-- A row that breaks a CHECK, of this or an older version, does not stop this script: the runner turns
-- the CHECKs off, because a new column makes SQLite test all of them. The row stays as it is.
-- WARNING: another value needs another CHECK, so a rebuild of `cameras`; see migration 8 for what
-- that would do to motion_masks. A rebuild copies the rows without the CHECKs, so it has to look for
-- unknown values itself, and set those of the motion columns to their defaults.
ALTER TABLE cameras ADD COLUMN motion_detect TEXT NOT NULL DEFAULT 'auto'
  CHECK (motion_detect IN ('auto', 'on', 'off'));
ALTER TABLE cameras ADD COLUMN motion_method TEXT NOT NULL DEFAULT 'average'
  CHECK (motion_method IN ('difference', 'average', 'mixture', 'census', 'flow'));
ALTER TABLE cameras ADD COLUMN motion_sensitivity TEXT NOT NULL DEFAULT 'medium'
  CHECK (motion_sensitivity IN ('low', 'medium', 'high'));
ALTER TABLE cameras ADD COLUMN motion_device TEXT NOT NULL DEFAULT 'auto'
  CHECK (motion_device IN ('auto', 'cpu', 'gpu'));
PRAGMA user_version = 9;
