-- Migration 6 (ADR 0009 section 2.7; ticket #291). Append-only: never edit a released migration.
-- Users, sessions and the token role. The password hash is a PHC string (never a password); a
-- session is stored by the sha256 of its id (never the id); no column holds a CSRF token.
-- Role codes are core's `Role::code`: 1 viewer, 2 admin. `ON DELETE CASCADE` fires only with
-- `PRAGMA foreign_keys = ON`, which the open sequence sets on every connection.
CREATE TABLE users (
  id                      INTEGER PRIMARY KEY AUTOINCREMENT,
  name                    TEXT    NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 32),
  role                    INTEGER NOT NULL CHECK (role IN (1, 2)),
  password_hash           TEXT    NOT NULL CHECK (length(password_hash) BETWEEN 1 AND 256),
  disabled                INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1)),
  created_at_ms           INTEGER NOT NULL,
  password_changed_at_ms  INTEGER NOT NULL,
  preferences             TEXT    NOT NULL DEFAULT '{}' CHECK (length(preferences) <= 2048)
) STRICT;
CREATE TABLE sessions (
  digest        BLOB    PRIMARY KEY CHECK (length(digest) = 32),
  user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
  created_at_ms INTEGER NOT NULL,
  last_seen_ms  INTEGER NOT NULL,
  expires_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX sessions_user ON sessions (user_id);
CREATE TABLE auth_keys (
  id       INTEGER PRIMARY KEY CHECK (id = 1),
  csrf_key BLOB    NOT NULL CHECK (length(csrf_key) = 32)
) STRICT;
CREATE TABLE auth_generation (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  n  INTEGER NOT NULL
) STRICT;
INSERT INTO auth_generation (id, n) VALUES (1, 0);

-- Existing tokens keep their row and become viewers (the column default).
ALTER TABLE api_tokens ADD COLUMN role INTEGER NOT NULL DEFAULT 1 CHECK (role IN (1, 2));

-- `auth_generation.n` moves on every change that matters to authentication, so a second handle
-- sees it (ADR 0009 section 7). Not on `last_seen_ms` or `last_used_at_ms` updates.
CREATE TRIGGER users_auth_ins AFTER INSERT ON users BEGIN
  UPDATE auth_generation SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER users_auth_upd AFTER UPDATE ON users BEGIN
  UPDATE auth_generation SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER users_auth_del AFTER DELETE ON users BEGIN
  UPDATE auth_generation SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER sessions_auth_ins AFTER INSERT ON sessions BEGIN
  UPDATE auth_generation SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER sessions_auth_del AFTER DELETE ON sessions BEGIN
  UPDATE auth_generation SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER tokens_auth_ins AFTER INSERT ON api_tokens BEGIN
  UPDATE auth_generation SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER tokens_auth_del AFTER DELETE ON api_tokens BEGIN
  UPDATE auth_generation SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER tokens_auth_upd AFTER UPDATE OF revoked, role, digest ON api_tokens BEGIN
  UPDATE auth_generation SET n = n + 1 WHERE id = 1; END;
CREATE TRIGGER auth_keys_auth_upd AFTER UPDATE ON auth_keys BEGIN
  UPDATE auth_generation SET n = n + 1 WHERE id = 1; END;
PRAGMA user_version = 6;
