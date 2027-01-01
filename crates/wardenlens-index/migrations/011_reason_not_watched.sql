-- Migration 11 (ADR 0017 sections 4 and 6; ticket #942). Append-only: never edit a released
-- migration. Filter reason 5, "only where the user does not watch", fits the CHECK of migration 7,
-- so no table changes. But a build from before does not know it, nor the areas behind it: it must
-- refuse the file as too new.
PRAGMA user_version = 11;
