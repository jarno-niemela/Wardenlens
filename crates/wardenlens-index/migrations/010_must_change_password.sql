-- Migration 10 (ADR 0020 sections 4 and 11; ticket #923). Append-only: never edit a released
-- migration. 1: the password was generated for the user, who must choose another one at the next
-- login. Every existing password was chosen by a person, so 0. The trigger `users_auth_upd` of
-- migration 6 covers the new column too.
ALTER TABLE users ADD COLUMN must_change_password INTEGER NOT NULL DEFAULT 0
  CHECK (must_change_password IN (0, 1));
PRAGMA user_version = 10;
