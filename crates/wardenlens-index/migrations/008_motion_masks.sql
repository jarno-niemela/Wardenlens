-- Migration 8 (ADR 0017 section 4, "Storage"; ticket #826). Append-only: never edit a released
-- migration. The motion mask of a camera: what the service learned, and the areas a user drew. Both
-- are opaque here. Each value carries its own format version, which core checks when it decodes the
-- value, so a new format needs no migration. A camera without a row is normal. The mask goes with
-- the camera, in the same statement, because a camera added later may look elsewhere.
-- areas_revision counts the writes of areas; 0 is "never written". learned is last, so that reading
-- the areas does not walk through its pages.
CREATE TABLE motion_masks (
  camera_id      TEXT    PRIMARY KEY REFERENCES cameras (id) ON DELETE CASCADE,
  areas_revision INTEGER NOT NULL DEFAULT 0 CHECK (areas_revision >= 0),
  areas          BLOB    CHECK (areas IS NULL OR length(areas) BETWEEN 1 AND 4096),
  learned        BLOB    CHECK (learned IS NULL OR length(learned) BETWEEN 1 AND 49152),
  CHECK ((areas IS NULL) = (areas_revision = 0))
) STRICT;
PRAGMA user_version = 8;
