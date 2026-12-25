#!/usr/bin/env python3
"""ADR 0017 section 6: the new columns, indexes and statements on synthetic rows. Run: python3 -I store.py"""
import random, sqlite3

db = sqlite3.connect(":memory:")
db.executescript("""
CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, camera_id TEXT NOT NULL, kind INTEGER NOT NULL, sources INTEGER NOT NULL,
  started_at_ms INTEGER NOT NULL, ended_at_ms INTEGER, end_reason INTEGER, updated_at_ms INTEGER NOT NULL) STRICT;
CREATE INDEX events_camera_start ON events (camera_id, started_at_ms, id);
CREATE INDEX events_start ON events (started_at_ms, id);
CREATE TABLE segments (id INTEGER PRIMARY KEY, tier INTEGER NOT NULL, ended_at_ms INTEGER NOT NULL, bytes INTEGER NOT NULL) STRICT;
CREATE INDEX segments_tier_end ON segments (tier, ended_at_ms, id, bytes);
INSERT INTO events VALUES (1, 'cam-a', 1, 1, 5, 9, 1, 9);
ALTER TABLE events ADD COLUMN verdict INTEGER NOT NULL DEFAULT 0 CHECK (verdict BETWEEN 0 AND 3 AND (verdict = 0 OR kind = 1));
ALTER TABLE events ADD COLUMN filter_reason INTEGER CHECK ((filter_reason IS NOT NULL) = (verdict = 3) AND (filter_reason IS NULL OR filter_reason BETWEEN 1 AND 15));
CREATE INDEX events_filtered ON events (camera_id, started_at_ms, id) WHERE verdict = 3;
CREATE INDEX events_pending ON events (id) WHERE verdict = 1;""")
print("old row:", db.execute("SELECT verdict, filter_reason FROM events WHERE id = 1").fetchone())
for bad in ("verdict = 3", "filter_reason = 1", "verdict = 4", "verdict = 2, kind = 2"):
    try:
        db.execute(f"UPDATE events SET {bad} WHERE id = 1")
        print("ACCEPTED", bad)
    except sqlite3.IntegrityError:
        print("refused:", bad)
random.seed(1)
rows = [(random.choice(("cam-a", "cam-b")), 100 + n, None if n % 400 == 0 else 200 + n, v, 1 if v == 3 else None)
        for n in range(20000) for v in (random.choice((0, 2, 3)),)]
db.executemany("INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, updated_at_ms, verdict, filter_reason) VALUES (?1, 1, 1, ?2, ?3, 9999999, ?4, ?5)", rows)
PRUNE = """DELETE FROM events WHERE id IN (SELECT id FROM events WHERE camera_id = ?1 AND verdict = 3 AND ended_at_ms IS NOT NULL
  ORDER BY started_at_ms DESC, id DESC LIMIT 250 OFFSET 20)"""
LATE = """UPDATE events SET verdict = ?2, filter_reason = ?3 WHERE id = ?1 AND ended_at_ms IS NOT NULL AND (verdict = 1 OR (verdict = 0 AND ?2 = 2) OR (verdict = 3 AND ?2 IN (0, 2)))"""
LIST = """SELECT id FROM events WHERE camera_id = ?1 AND verdict = 3 AND started_at_ms < ?2 ORDER BY started_at_ms DESC, id DESC LIMIT 50"""
CRASH = """UPDATE events SET verdict = 0, filter_reason = NULL WHERE ended_at_ms IS NULL AND verdict = 3"""  # in recover_open
RECOVER = """UPDATE events SET verdict = 0, filter_reason = NULL WHERE id IN (SELECT id FROM events WHERE verdict = 1 LIMIT 250)"""
NEWEST = """SELECT MAX(COALESCE((SELECT MAX(ended_at_ms) FROM segments WHERE tier = 0), 0), COALESCE((SELECT MAX(ended_at_ms) FROM segments WHERE tier = 1), 0),
  COALESCE((SELECT MAX(ended_at_ms) FROM events WHERE verdict = 3), 0))"""  # read once, before the first RECENT
# ?2 is hold: ended_at_ms is when the motion stopped, the event closes hold later
RECENT = """UPDATE events SET verdict = 0, filter_reason = NULL WHERE id IN (SELECT id FROM events WHERE verdict = 3 AND ended_at_ms > ?1 - 30000 - ?2 LIMIT 250)"""
for name, sql, args in (("prune", PRUNE, ("cam-a",)), ("late verdict", LATE, (5, 3, 1)), ("list filtered", LIST, ("cam-a", 10**6)), ("recover pending", RECOVER, ()), ("newest stored time", NEWEST, ()), ("recover just closed", RECENT, (0, 5000))):
    print(name, "|", "; ".join(r[3] for r in db.execute("EXPLAIN QUERY PLAN " + sql, args)))
others = db.execute("SELECT COUNT(*) FROM events WHERE verdict <> 3 OR ended_at_ms IS NULL").fetchone()
while db.execute(PRUNE, ("cam-a",)).rowcount:
    pass
print("closed filtered rows left:", db.execute("SELECT camera_id, COUNT(*) FROM events WHERE verdict = 3 AND ended_at_ms IS NOT NULL GROUP BY 1").fetchall())
print("other rows untouched:", others == db.execute("SELECT COUNT(*) FROM events WHERE verdict <> 3 OR ended_at_ms IS NULL").fetchone())
print("late verdicts on a closed row, from to stored:", end="")
for old in range(4):
    for new in range(4):
        db.execute("UPDATE events SET ended_at_ms = 7000, verdict = ?1, filter_reason = ?2 WHERE id = 1", (old, 1 if old == 3 else None))
        db.execute(LATE, (1, new, 1 if new == 3 else None))
        print(f" {old}>{new}:{db.execute('SELECT verdict FROM events WHERE id = 1').fetchone()[0]}", end="")
print("\nafter the start-up:", end=" ")
db.execute(CRASH)
while db.execute(RECOVER).rowcount:
    pass
print(db.execute("SELECT COUNT(*) FROM events WHERE verdict = 1 OR (verdict = 3 AND ended_at_ms IS NULL)").fetchone()[0], "pending or open filtered")
db.execute("DELETE FROM events")
db.executemany("INSERT INTO events VALUES (?1, 'cam-a', 1, 1, ?2 - 1000, ?2, 1, ?2, 3, 1)", [(n, 1_000_000 - n * 10_000) for n in range(1, 8)])  # closed 10 to 70 s before the crash
db.execute("INSERT INTO segments VALUES (1, 1, 990000, 1)")  # the newest segment row is a little older than the crash
newest = db.execute(NEWEST).fetchone()[0]
while db.execute(RECENT, (newest, 5000)).rowcount:
    pass
print("closed 10 to 70 s before the crash, still filtered:", [(1_000_000 - r[0]) // 1000 for r in db.execute("SELECT ended_at_ms FROM events WHERE verdict = 3 ORDER BY id")])
