//! Every SQL statement of the crate, and the only code that touches `rusqlite` (SEC-10: one
//! choke point for writes). What is enforced, and by what:
//!
//! 1. **The compiler: no code outside this file can run SQL.** The connection is a [`Db`], a
//!    newtype whose `rusqlite::Connection` field is private to this module. Outside it there is no
//!    `.execute`, `.query_row`, `.pragma_update`, `.prepare_with_flags`, `.transaction` or any other
//!    driver method on it; the only ways to run SQL are the functions below.
//! 2. **The compiler: no SQL is built from data.** Those functions take a `&'static str` (writes
//!    and setup) or a [`ReadSql`] (reads), and values only travel as bound parameters.
//! 3. **The compiler: reads are a pass-list.** [`prepare`] and [`query_row`] take a [`ReadSql`],
//!    a token whose constructor is private to this module and which exists only for the reviewed
//!    `SELECT`s and getter pragmas below (a test checks every one). It is not a shape check:
//!    `sqlite3_stmt_readonly` is true for `COMMIT`, `ATTACH`, `PRAGMA locking_mode = ...` and more,
//!    so the token, not that flag, decides what a read is.
//!    As defence in depth `prepare` also refuses, at run time, a statement that is not
//!    `readonly()` or returns no column (`IndexError::NotReadOnly`).
//! 4. **The compiler: a data write bumps the generation.** [`WriteTx::write`] and
//!    [`WriteTx::write_batch`] need a `&WriteTx`, which only [`write_tx`] makes, and it runs
//!    [`BUMP_GENERATION`] before `COMMIT`. They keep `&'static str` rather than a token because a
//!    `WriteTx` is already the proof that the bump will follow, and the migration scripts are
//!    whole files. At run time they refuse every statement that `sqlite3_stmt_readonly` calls
//!    read-only, which **includes** transaction control (`COMMIT`, `ROLLBACK`, `SAVEPOINT`, ...),
//!    `ATTACH`, `DETACH`, `REINDEX`, getter pragmas and pragmas like `foreign_keys = ON`,
//!    `locking_mode` and `optimize` (a migration may not use them): none is a data write, and
//!    transaction control would end the transaction before the bump
//!    (`IndexError::NotADataWrite`). They also check `is_autocommit()` before and after every
//!    statement, because `INSERT OR ROLLBACK` ends the transaction without being read-only
//!    (`IndexError::TransactionEnded`).
//! 5. **By convention, checked by test:** [`execute_unversioned`], [`query_row_unversioned`] and
//!    [`unversioned_tx`] do not bump. They are the setup wrappers (the creation bootstrap,
//!    connection pragmas, the reference schema) and the `hygiene` test limits them to `open.rs`
//!    and `migrate.rs`. That limit is a text check, not the compiler.

use rusqlite::{Connection, Params, Result, Row, Statement};

use crate::error::IndexError;

// The column list of a full row is repeated in `GET` and `LIST` on purpose, in the order
// `rows::decode_segment` reads it: a `concat!` would be one more way to build SQL.
pub(crate) const INSERT: &str = "INSERT INTO segments \
    (camera_id, started_at_ms, duration_ms, ended_at_ms, bytes, frame_count, tier) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

pub(crate) const GET: ReadSql = ReadSql(
    "SELECT id, camera_id, started_at_ms, duration_ms, ended_at_ms, \
    bytes, frame_count, tier FROM segments WHERE id = ?1",
);

/// ?1 camera, ?2 `from` minus the longest duration, ?3 `to`, ?4 `from`, ?5 and ?6 the cursor
/// position `(started_at_ms, id)`, ?7 the row count to fetch.
pub(crate) const LIST: ReadSql = ReadSql(
    "SELECT id, camera_id, started_at_ms, duration_ms, ended_at_ms, \
    bytes, frame_count, tier FROM segments \
    WHERE camera_id = ?1 AND started_at_ms >= ?2 AND started_at_ms < ?3 AND ended_at_ms > ?4 \
    AND (started_at_ms, id) > (?5, ?6) \
    ORDER BY started_at_ms, id LIMIT ?7",
);

/// ?1 id, ?2 the new tier, ?3 the tier it must be on now.
pub(crate) const SET_TIER: &str = "UPDATE segments SET tier = ?2 WHERE id = ?1 AND tier = ?3";

pub(crate) const TIER_OF: ReadSql = ReadSql("SELECT tier FROM segments WHERE id = ?1");

pub(crate) const DELETE: &str = "DELETE FROM segments WHERE id = ?1";

/// ?1 tier, ?2 and ?3 the keyset position `(ended_at_ms, id)` to continue after, ?4 the row count.
pub(crate) const OLDEST: ReadSql = ReadSql(
    "SELECT id, tier, bytes, ended_at_ms FROM segments \
    WHERE tier = ?1 AND (ended_at_ms, id) > (?2, ?3) ORDER BY ended_at_ms, id LIMIT ?4",
);

/// ?1 tier. The last row of [`OLDEST`]'s order.
pub(crate) const NEWEST: ReadSql = ReadSql(
    "SELECT id, tier, bytes, ended_at_ms FROM segments \
    WHERE tier = ?1 ORDER BY ended_at_ms DESC, id DESC LIMIT 1",
);

pub(crate) const BYTES_BY_TIER: ReadSql = ReadSql(
    "SELECT tier, SUM(bytes), COUNT(*), MIN(bytes), MAX(bytes) FROM segments GROUP BY tier",
);

pub(crate) const LATEST_START: ReadSql =
    ReadSql("SELECT MAX(started_at_ms) FROM segments WHERE camera_id = ?1");

// The camera registry (ticket #50). The column list is repeated in `GET_CAMERA` and `LIST_CAMERAS`
// on purpose, in the order `cameras::decode` reads it.

/// ?1 id, ?2 model, ?3 port, ?4 main path, ?5 sub path or NULL, ?6 now, ?7 Basic opt-in (0 or 1). A new row gets `?6` as
/// both timestamps; an existing row keeps `created_at_ms`, `registration` (see
/// [`RENEW_REGISTRATION`]) and the motion settings.
pub(crate) const UPSERT_CAMERA: &str = "INSERT INTO cameras \
    (id, model, rtsp_port, main_path, sub_path, created_at_ms, updated_at_ms, allow_basic_auth, \
    registration) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, random()) \
    ON CONFLICT (id) DO UPDATE SET model = excluded.model, rtsp_port = excluded.rtsp_port, \
    main_path = excluded.main_path, sub_path = excluded.sub_path, \
    updated_at_ms = excluded.updated_at_ms, allow_basic_auth = excluded.allow_basic_auth";

/// Insert only: a row with the id makes this a constraint error (the caller checks first).
pub(crate) const INSERT_CAMERA: &str = "INSERT INTO cameras \
    (id, model, rtsp_port, main_path, sub_path, created_at_ms, updated_at_ms, allow_basic_auth, \
    registration) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, random())";

pub(crate) const GET_CAMERA: ReadSql = ReadSql(
    "SELECT id, model, rtsp_port, main_path, sub_path, created_at_ms, updated_at_ms, \
    allow_basic_auth, registration \
    FROM cameras WHERE id = ?1",
);

/// ?1 the row count to fetch.
pub(crate) const LIST_CAMERAS: ReadSql = ReadSql(
    "SELECT id, model, rtsp_port, main_path, sub_path, created_at_ms, updated_at_ms, \
    allow_basic_auth, registration \
    FROM cameras ORDER BY id LIMIT ?1",
);

/// ?1 id, ?2 Basic opt-in (0 or 1), ?3 now. Only the flag and `updated_at_ms` change.
pub(crate) const SET_CAMERA_BASIC_AUTH: &str =
    "UPDATE cameras SET allow_basic_auth = ?2, updated_at_ms = ?3 WHERE id = ?1";

/// ?1 id. In the order `motion::read` reads it. Not part of [`GET_CAMERA`], so that a value that is
/// not known cannot make a camera unreadable.
pub(crate) const MOTION_SETTINGS: ReadSql = ReadSql(
    "SELECT motion_detect, motion_method, motion_sensitivity, motion_device \
    FROM cameras WHERE id = ?1",
);

/// ?1 id, ?2 to ?5 as [`MOTION_SETTINGS`] reads them, ?6 now.
pub(crate) const SET_MOTION_SETTINGS: &str = "UPDATE cameras SET motion_detect = ?2, \
    motion_method = ?3, motion_sensitivity = ?4, motion_device = ?5, updated_at_ms = ?6 \
    WHERE id = ?1";

pub(crate) const CAMERA_EXISTS: ReadSql = ReadSql("SELECT count(*) FROM cameras WHERE id = ?1");

pub(crate) const CAMERA_COUNT: ReadSql = ReadSql("SELECT count(*) FROM cameras");

/// ?1 id, ?2 port, ?3 main path, ?4 sub path or NULL: 1 when the camera has exactly these, so that
/// it still shows the same view, as far as the index can know.
pub(crate) const SAME_STREAMS: ReadSql = ReadSql(
    "SELECT count(*) FROM cameras WHERE id = ?1 AND rtsp_port = ?2 AND main_path = ?3 \
    AND sub_path IS ?4",
);

/// ?1 id. From here on the id stands for another view.
pub(crate) const RENEW_REGISTRATION: &str =
    "UPDATE cameras SET registration = random() WHERE id = ?1";

/// Removes the registry row and, by the foreign key of `motion_masks`, the mask of the camera.
/// Segments carry no foreign key and stay (ADR 0005 section 5).
pub(crate) const DELETE_CAMERA: &str = "DELETE FROM cameras WHERE id = ?1";

/// The camera ids that have segments but no registry row, ?1 the row count to fetch.
pub(crate) const ORPHAN_CAMERAS: ReadSql = ReadSql(
    "SELECT DISTINCT s.camera_id FROM segments s LEFT JOIN cameras c ON c.id = s.camera_id \
    WHERE c.id IS NULL ORDER BY s.camera_id LIMIT ?1",
);

// The motion masks (ticket #826, ADR 0017 section 4). Each value has its own statements, and none
// names the other value. Both are in one row, so SQLite may rewrite both when one is saved.
// The reads start at the camera, so that they find no row for a registration that is gone and NULL
// for a camera without a mask.

/// ?1 camera, ?2 the number of its registration.
pub(crate) const REGISTRATION_EXISTS: ReadSql =
    ReadSql("SELECT 1 FROM cameras WHERE id = ?1 AND registration = ?2");

/// ?1 camera, ?2 the number of its registration.
pub(crate) const LEARNED_MASK: ReadSql = ReadSql(
    "SELECT m.learned FROM cameras c LEFT JOIN motion_masks m ON m.camera_id = c.id \
    WHERE c.id = ?1 AND c.registration = ?2",
);

/// ?1 camera, ?2 the number of its registration.
pub(crate) const MASK_AREAS: ReadSql = ReadSql(
    "SELECT COALESCE(m.areas_revision, 0), m.areas FROM cameras c \
    LEFT JOIN motion_masks m ON m.camera_id = c.id WHERE c.id = ?1 AND c.registration = ?2",
);

/// ?1 camera, ?2 the number of its registration.
pub(crate) const AREAS_REVISION: ReadSql = ReadSql(
    "SELECT COALESCE(m.areas_revision, 0) FROM cameras c \
    LEFT JOIN motion_masks m ON m.camera_id = c.id WHERE c.id = ?1 AND c.registration = ?2",
);

/// ?1 camera.
pub(crate) const DELETE_MASK: &str = "DELETE FROM motion_masks WHERE camera_id = ?1";

/// ?1 camera, ?2 the learned state.
pub(crate) const SAVE_LEARNED_MASK: &str = "INSERT INTO motion_masks (camera_id, learned) \
    VALUES (?1, ?2) ON CONFLICT (camera_id) DO UPDATE SET learned = excluded.learned";

/// ?1 camera, ?2 the new revision, ?3 the areas. The caller has compared the revision in the same
/// transaction.
pub(crate) const SAVE_MASK_AREAS: &str = "INSERT INTO motion_masks \
    (camera_id, areas_revision, areas) VALUES (?1, ?2, ?3) ON CONFLICT (camera_id) DO UPDATE SET \
    areas_revision = excluded.areas_revision, areas = excluded.areas";

// The API tokens (ticket #65). Plain data access: nothing here hashes or compares a secret.

pub(crate) const TOKEN_EXISTS: ReadSql = ReadSql("SELECT count(*) FROM api_tokens WHERE id = ?1");

pub(crate) const TOKEN_COUNT: ReadSql = ReadSql("SELECT count(*) FROM api_tokens");

/// ?1 id, ?2 digest, ?3 name, ?4 created at, ?5 role code.
pub(crate) const INSERT_TOKEN: &str = "INSERT INTO api_tokens \
    (id, digest, name, created_at_ms, role) VALUES (?1, ?2, ?3, ?4, ?5)";

pub(crate) const FIND_TOKEN: ReadSql =
    ReadSql("SELECT digest, revoked, role FROM api_tokens WHERE id = ?1");

/// ?1 the row count to fetch. `rowid` is insertion order.
pub(crate) const LIST_TOKENS: ReadSql = ReadSql(
    "SELECT id, name, created_at_ms, last_used_at_ms, revoked, role FROM api_tokens \
    ORDER BY rowid LIMIT ?1",
);

/// ?1 id. Only an active token changes.
pub(crate) const REVOKE_TOKEN: &str =
    "UPDATE api_tokens SET revoked = 1 WHERE id = ?1 AND revoked = 0";

/// ?1 id, ?2 now, ?3 the latest `last_used_at_ms` that still counts as old enough
/// (`now - TOUCH_INTERVAL_MS`). The rate limit lives in this predicate.
pub(crate) const TOUCH_TOKEN: &str = "UPDATE api_tokens SET last_used_at_ms = ?2 \
    WHERE id = ?1 AND (last_used_at_ms IS NULL OR last_used_at_ms <= ?3)";

/// Same predicate as [`TOUCH_TOKEN`] as a read, so a token used a moment ago takes no write lock.
pub(crate) const TOKEN_TOUCH_DUE: ReadSql = ReadSql(
    "SELECT count(*) FROM api_tokens \
    WHERE id = ?1 AND (last_used_at_ms IS NULL OR last_used_at_ms <= ?2)",
);

// The users and sessions (ticket #291, ADR 0009 section 2.7). Plain data access: the password hash
// is stored and returned as text, a session by its digest; nothing here hashes or compares a
// secret. The user column list is repeated in `LIST_USERS` and `FIND_USER` on purpose, in the
// order `auth::decode_user` reads it.

/// The per-install CSRF key (ADR 0009 section 3.2); the only row, id 1.
pub(crate) const CSRF_KEY: ReadSql = ReadSql("SELECT csrf_key FROM auth_keys WHERE id = 1");

/// The generation the auth snapshot polls (ADR 0009 section 7).
pub(crate) const AUTH_GENERATION: ReadSql = ReadSql("SELECT n FROM auth_generation WHERE id = 1");

/// ?1 the 32 key bytes. First start only: an existing row stays (ADR 0009 section 3.2).
pub(crate) const INSERT_AUTH_KEY: &str =
    "INSERT OR IGNORE INTO auth_keys (id, csrf_key) VALUES (1, ?1)";

pub(crate) const USER_COUNT: ReadSql = ReadSql("SELECT count(*) FROM users");

/// ?1 name.
pub(crate) const USER_NAME_EXISTS: ReadSql = ReadSql("SELECT count(*) FROM users WHERE name = ?1");

/// ?1 the row count to fetch.
pub(crate) const LIST_USERS: ReadSql = ReadSql(
    "SELECT id, name, role, password_hash, disabled, created_at_ms, password_changed_at_ms, \
    preferences, must_change_password FROM users ORDER BY id LIMIT ?1",
);

/// ?1 id.
pub(crate) const FIND_USER: ReadSql = ReadSql(
    "SELECT id, name, role, password_hash, disabled, created_at_ms, password_changed_at_ms, \
    preferences, must_change_password FROM users WHERE id = ?1",
);

/// ?1 id. Whether the user exists: no other column is read, so that a row with an odd value can still
/// be changed.
pub(crate) const USER_BY_ID: ReadSql = ReadSql("SELECT id FROM users WHERE id = ?1");

/// ?1 name.
pub(crate) const USER_BY_NAME: ReadSql = ReadSql("SELECT id FROM users WHERE name = ?1");

/// The users who can manage the others (2 is core's `Role::Admin`).
pub(crate) const ACTIVE_ADMINS: ReadSql =
    ReadSql("SELECT count(*) FROM users WHERE role = 2 AND disabled = 0");

/// ?1 digest, ?2 now. The user of a session that is alive, if active and an admin.
pub(crate) const ADMIN_OF_SESSION: ReadSql = ReadSql(
    "SELECT u.id FROM sessions s JOIN users u ON u.id = s.user_id \
    WHERE s.digest = ?1 AND s.expires_at_ms > ?2 AND u.disabled = 0 AND u.role = 2",
);

/// ?1 digest, ?2 now, ?3 user id, ?4 the `password_changed_at` that is expected, or NULL for any.
/// 1 when the session is alive and belongs to this user, who is active.
pub(crate) const OWN_SESSION: ReadSql = ReadSql(
    "SELECT count(*) FROM sessions s JOIN users u ON u.id = s.user_id \
    WHERE s.digest = ?1 AND s.expires_at_ms > ?2 AND u.id = ?3 AND u.disabled = 0 \
    AND (?4 IS NULL OR u.password_changed_at_ms = ?4)",
);

/// ?1 name, ?2 role code, ?3 hash, ?4 now (creation and first password change), ?5 whether the
/// password must be changed. The preferences take the column default.
pub(crate) const INSERT_USER: &str = "INSERT INTO users \
    (name, role, password_hash, created_at_ms, password_changed_at_ms, must_change_password) \
    VALUES (?1, ?2, ?3, ?4, ?4, ?5)";

/// ?1 id, ?2 the preferences document.
pub(crate) const SET_PREFERENCES: &str = "UPDATE users SET preferences = ?2 WHERE id = ?1";

/// ?1 id, ?2 hash, ?3 now, ?4 the latest instant a reader accepts, ?5 must change. `MAX(?3, old + 1)`:
/// strictly greater, so a change in the same millisecond is still seen. A row already at ?4
/// matches nothing, so the stored value never passes what `UnixMs` (and the reader) accepts.
pub(crate) const SET_PASSWORD: &str = "UPDATE users SET password_hash = ?2, \
    password_changed_at_ms = MAX(?3, password_changed_at_ms + 1), must_change_password = ?5 \
    WHERE id = ?1 AND password_changed_at_ms < ?4";

/// ?1 name, ?2 new hash, ?3 the hash that was verified. A rehash (ADR 0009 section 5.2): it leaves
/// `password_changed_at_ms` alone and a stale ?3 matches nothing, so a concurrent `passwd` is never
/// overwritten.
pub(crate) const REHASH_PASSWORD: &str =
    "UPDATE users SET password_hash = ?2 WHERE name = ?1 AND password_hash = ?3";

/// ?1 id, ?2 role code. The same role again changes no row.
pub(crate) const SET_ROLE: &str = "UPDATE users SET role = ?2 WHERE id = ?1 AND role <> ?2";

/// ?1 id. A user who is disabled already is matched too.
pub(crate) const DISABLE_USER: &str = "UPDATE users SET disabled = 1 WHERE id = ?1";

/// ?1 id. An active user changes no row.
pub(crate) const ENABLE_USER: &str =
    "UPDATE users SET disabled = 0 WHERE id = ?1 AND disabled <> 0";

/// ?1 id.
pub(crate) const DELETE_USER: &str = "DELETE FROM users WHERE id = ?1";

/// ?1 user id. Explicit, so it does not depend on `foreign_keys` (ADR 0009 section 2.6).
pub(crate) const DELETE_SESSIONS_OF_USER: &str = "DELETE FROM sessions WHERE user_id = ?1";

/// ?1 now. The users who have a session that has not ended, with how many.
pub(crate) const COUNT_ACTIVE_SESSIONS: ReadSql = ReadSql(
    "SELECT user_id, count(*) FROM sessions WHERE expires_at_ms > ?1 GROUP BY user_id ORDER BY user_id",
);

/// ?1 digest.
pub(crate) const FIND_SESSION: ReadSql = ReadSql(
    "SELECT user_id, created_at_ms, last_seen_ms, expires_at_ms FROM sessions WHERE digest = ?1",
);

/// ?1 digest, ?2 user id, ?3 created, ?4 last seen, ?5 expires, ?6 the `password_changed_at` the
/// login verified, or NULL when the caller checked the user in the same transaction. Zero rows when
/// the user changed or is gone.
pub(crate) const INSERT_SESSION_FOR_LOGIN: &str = "INSERT INTO sessions \
    (digest, user_id, created_at_ms, last_seen_ms, expires_at_ms) \
    SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS \
    (SELECT 1 FROM users WHERE id = ?2 AND (?6 IS NULL OR password_changed_at_ms = ?6) \
    AND disabled = 0)";

/// ?1 digest.
pub(crate) const DELETE_SESSION: &str = "DELETE FROM sessions WHERE digest = ?1";

/// ?1 the presented digest, ?2 the new digest (never deleted by its own login).
pub(crate) const REVOKE_PRESENTED: &str = "DELETE FROM sessions WHERE digest = ?1 AND digest <> ?2";

/// ?1 now. `now >= expires_at_ms` is ended.
pub(crate) const PRUNE_EXPIRED: &str = "DELETE FROM sessions WHERE expires_at_ms <= ?1";

/// ?1 user id, ?2 how many of the user's **other** sessions stay, ?3 the new session, which is
/// never evicted. The most recently used stay; of equal ones the newer row (`rowid` is insertion
/// order).
pub(crate) const EVICT_USER_SESSIONS: &str = "DELETE FROM sessions WHERE digest IN \
    (SELECT digest FROM sessions WHERE user_id = ?1 AND digest <> ?3 \
    ORDER BY last_seen_ms DESC, rowid DESC LIMIT -1 OFFSET ?2)";

/// ?1 how many **other** sessions stay in all, ?2 the new session. The order of
/// [`EVICT_USER_SESSIONS`].
pub(crate) const EVICT_ALL_SESSIONS: &str = "DELETE FROM sessions WHERE digest IN \
    (SELECT digest FROM sessions WHERE digest <> ?2 \
    ORDER BY last_seen_ms DESC, rowid DESC LIMIT -1 OFFSET ?1)";

/// ?1 digest, ?2 when it was used, ?3 its new end. Both columns or none: a missing session is not
/// recreated, an ended one stays ended and a later use is not moved back (ADR 0020 section 1).
pub(crate) const FLUSH_LAST_SEEN: &str = "UPDATE sessions SET last_seen_ms = ?2, \
    expires_at_ms = ?3 WHERE digest = ?1 AND last_seen_ms < ?2 AND expires_at_ms > ?2";

/// ?1 the former absolute limit, ?2 the latest `last_seen` that the former idle limit had ended.
/// The rows an earlier version wrote under its defaults (ADR 0020 section 1).
pub(crate) const DELETE_ENDED_BY_OLD_DEFAULTS: &str = "DELETE FROM sessions \
    WHERE expires_at_ms = created_at_ms + ?1 AND last_seen_ms <= ?2";

/// ?1 the idle limit, ms. Only ever lowers.
pub(crate) const LOWER_TO_IDLE_LIMIT: &str = "UPDATE sessions \
    SET expires_at_ms = last_seen_ms + ?1 WHERE expires_at_ms > last_seen_ms + ?1";

/// ?1 the absolute limit, ms. Only ever lowers.
pub(crate) const LOWER_TO_ABSOLUTE_LIMIT: &str = "UPDATE sessions \
    SET expires_at_ms = created_at_ms + ?1 WHERE expires_at_ms > created_at_ms + ?1";

// The events (ticket #312, ADR 0007 section 8). The column list is repeated in `GET_EVENT` and the
// four listings on purpose, in the order `events::decode_event` reads it.

/// The monotonic upsert, the only writer of event rows. ?1 id, ?2 camera, ?3 kind code, ?4 source
/// bits, ?5 start, ?6 end or NULL, ?7 end reason code or NULL, ?8 the wall clock of the write, ?9
/// verdict code, ?10 filter reason code or NULL.
/// `MAX(?8, ?5)` keeps a backward wall-clock step from breaking `updated_at >= started_at`. A row
/// that has an end is never touched (0 rows changed), and `camera_id`, `kind` and `started_at_ms`
/// never change. A stored verdict 2 (`real`) is final.
pub(crate) const UPSERT_EVENT: &str = "INSERT INTO events \
    (id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms, \
    verdict, filter_reason) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, MAX(?8, ?5), ?9, ?10) \
    ON CONFLICT (id) DO UPDATE SET sources = events.sources | excluded.sources, \
    ended_at_ms = excluded.ended_at_ms, end_reason = excluded.end_reason, \
    updated_at_ms = MAX(events.updated_at_ms, excluded.updated_at_ms), \
    verdict = CASE WHEN events.verdict = 2 THEN 2 ELSE excluded.verdict END, \
    filter_reason = CASE WHEN events.verdict = 2 THEN NULL ELSE excluded.filter_reason END \
    WHERE events.ended_at_ms IS NULL";

/// A late verdict on a closed row. ?1 id, ?2 verdict code, ?3 filter reason code or NULL. Only the
/// two verdict columns change, and only as core's `Verdict::may_become` allows (a test compares
/// them): 1 to any other, 0 to 2, 3 to 2 or 0, and reason 5 (`not_watched`) to 1 (`usual_motion`).
pub(crate) const LATE_VERDICT: &str = "UPDATE events SET verdict = ?2, filter_reason = ?3 \
    WHERE id = ?1 AND ended_at_ms IS NOT NULL AND ((verdict = 1 AND ?2 <> 1) \
    OR (verdict = 0 AND ?2 = 2) OR (verdict = 3 AND ?2 IN (0, 2)) \
    OR (verdict = 3 AND filter_reason = 5 AND ?2 = 3 AND ?3 = 1))";

/// A user says that an event is no false alarm. ?1 id. Every verdict may become 2 (`real`), of an open and
/// of a closed row; only `motion` (kind 1) has one.
pub(crate) const MAKE_EVENT_REAL: &str = "UPDATE events SET verdict = 2, filter_reason = NULL \
    WHERE id = ?1 AND kind = 1 AND verdict <> 2";

/// ?1 id, ?2 the instant. Only an open row changes and `updated_at_ms` never goes down.
pub(crate) const TOUCH_EVENT: &str = "UPDATE events SET updated_at_ms = MAX(updated_at_ms, ?2) \
    WHERE id = ?1 AND ended_at_ms IS NULL";

/// ?1 end reason code, ?2 the row count: closes up to ?2 open rows at
/// `min(updated_at, started_at + 3,600,000)`. Nobody judged them to the end, so a verdict other than
/// 2 (`real`) becomes 0, which is shown.
pub(crate) const CLOSE_OPEN_EVENTS: &str = "UPDATE events SET \
    ended_at_ms = MIN(updated_at_ms, started_at_ms + 3600000), end_reason = ?1, \
    verdict = CASE WHEN verdict = 2 THEN 2 ELSE 0 END, filter_reason = NULL \
    WHERE id IN (SELECT id FROM events INDEXED BY events_open WHERE ended_at_ms IS NULL LIMIT ?2)";

/// ?1 the cut-off (`updated_at_ms` below it), ?2 the id to continue after, ?3 the row count. The
/// open rows not updated since the cut-off, by id.
pub(crate) const STALE_OPEN_EVENTS: ReadSql = ReadSql(
    "SELECT id FROM events INDEXED BY events_open WHERE ended_at_ms IS NULL \
    AND updated_at_ms < ?1 AND id > ?2 ORDER BY id LIMIT ?3",
);

/// ?1 id, ?2 the cut-off, ?3 end reason code. The same close as [`CLOSE_OPEN_EVENTS`], for one row
/// that is still open and still not updated since the cut-off.
pub(crate) const CLOSE_STALE_EVENT: &str = "UPDATE events SET \
    ended_at_ms = MIN(updated_at_ms, started_at_ms + 3600000), end_reason = ?3, \
    verdict = CASE WHEN verdict = 2 THEN 2 ELSE 0 END, filter_reason = NULL \
    WHERE id = ?1 AND ended_at_ms IS NULL AND updated_at_ms < ?2";

/// ?1 the start of this run. The newest stored time of the run before it: the latest end, not after
/// ?1, of any segment or filtered event; NULL when there is none. The segments are two lookups in
/// `segments_tier_end`; the filtered events are few (retention keeps 20 per camera).
pub(crate) const NEWEST_STORED_TIME: ReadSql = ReadSql(
    "SELECT MAX(ended) FROM ( \
    SELECT MAX(ended_at_ms) AS ended FROM segments WHERE tier = 0 AND ended_at_ms <= ?1 \
    UNION ALL SELECT MAX(ended_at_ms) FROM segments WHERE tier = 1 AND ended_at_ms <= ?1 \
    UNION ALL SELECT MAX(ended_at_ms) FROM events INDEXED BY events_filtered \
    WHERE verdict = 3 AND ended_at_ms <= ?1)",
);

/// The stored crash window; `crash::Recovery` decodes it and tells a damaged one.
pub(crate) const EVENT_RECOVERY: ReadSql =
    ReadSql("SELECT newest_ms, unfinished, seal FROM event_recovery WHERE id = 1");

/// ?1 the newest stored time or NULL, ?2 whether the recovery is unfinished, ?3 the seal.
pub(crate) const SET_EVENT_RECOVERY: &str = "INSERT INTO event_recovery \
    (id, newest_ms, unfinished, seal) VALUES (1, ?1, ?2, ?3) ON CONFLICT (id) DO UPDATE SET \
    newest_ms = excluded.newest_ms, unfinished = excluded.unfinished, seal = excluded.seal";

/// 1 when [`RESET_UNWATCHED`] with the same ?1 and ?2 would change a row.
pub(crate) const ANY_UNWATCHED: ReadSql = ReadSql(
    "SELECT EXISTS (SELECT 1 FROM events INDEXED BY events_pending WHERE verdict = 1) \
    OR EXISTS (SELECT 1 FROM events INDEXED BY events_filtered WHERE verdict = 3 \
    AND (ended_at_ms > ?1 OR ((sources & 8) <> 0 AND ended_at_ms > ?2)))",
);

/// Start-up, after [`CLOSE_OPEN_EVENTS`]: up to ?3 rows whose verdict nobody watched to its end
/// become 0. These are the pending ones, and the filtered ones that ended after ?1, or after the
/// earlier ?2 when the video analysis is among their sources (bit 8 of `sources`, ADR 0019 section 3).
pub(crate) const RESET_UNWATCHED: &str = "UPDATE events SET verdict = 0, filter_reason = NULL \
    WHERE id IN (SELECT id FROM events INDEXED BY events_pending WHERE verdict = 1 \
    UNION ALL SELECT id FROM events INDEXED BY events_filtered WHERE verdict = 3 \
    AND (ended_at_ms > ?1 OR ((sources & 8) <> 0 AND ended_at_ms > ?2)) LIMIT ?3)";

pub(crate) const EVENT_SEQUENCE: ReadSql =
    ReadSql("SELECT seq FROM sqlite_sequence WHERE name = 'events'");

pub(crate) const GET_EVENT: ReadSql = ReadSql(
    "SELECT id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms, \
    verdict, filter_reason FROM events WHERE id = ?1",
);

/// The listing of one camera, newest first. ?1 camera, ?2 `from` minus the longest event (the
/// bound of the **closed** rows), ?3 `to`, ?4 `from`, ?5 and ?6 the position `(started_at_ms, id)`
/// to continue before, ?7 the kind mask (bit `code`), ?8 the row count, ?9 1 to leave out the
/// filtered events and 0 to have them (few, so passing over them is cheap). The first select is the
/// closed rows (a range of `events_camera_start`); the second is every open row, however long ago
/// it started, read through the partial index `events_open` (named, so the planner cannot walk the
/// camera's whole history for them), so a stale open row is never hidden by the bound.
pub(crate) const LIST_EVENTS_CAMERA: ReadSql = ReadSql(
    "SELECT id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms, \
    verdict, filter_reason FROM events WHERE camera_id = ?1 AND started_at_ms >= ?2 AND started_at_ms < ?3 \
    AND ended_at_ms >= ?4 AND (started_at_ms, id) < (?5, ?6) AND (?7 & (1 << kind)) != 0 \
    AND (?9 = 0 OR verdict <> 3) \
    UNION ALL \
    SELECT id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms, \
    verdict, filter_reason FROM events INDEXED BY events_open WHERE camera_id = ?1 AND ended_at_ms IS NULL \
    AND started_at_ms < ?3 \
    AND (started_at_ms, id) < (?5, ?6) AND (?7 & (1 << kind)) != 0 \
    AND (?9 = 0 OR verdict <> 3) \
    ORDER BY started_at_ms DESC, id DESC LIMIT ?8",
);

/// [`LIST_EVENTS_CAMERA`] over every camera (`events_start`), without `?1`: ?1 `from` minus the
/// longest event, ?2 `to`, ?3 `from`, ?4 and ?5 the position, ?6 the kind mask, ?7 the row count, ?8 1 to
/// leave out the filtered events.
pub(crate) const LIST_EVENTS_ALL: ReadSql = ReadSql(
    "SELECT id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms, \
    verdict, filter_reason FROM events WHERE started_at_ms >= ?1 AND started_at_ms < ?2 \
    AND ended_at_ms >= ?3 AND (started_at_ms, id) < (?4, ?5) AND (?6 & (1 << kind)) != 0 \
    AND (?8 = 0 OR verdict <> 3) \
    UNION ALL \
    SELECT id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms, \
    verdict, filter_reason FROM events INDEXED BY events_open WHERE ended_at_ms IS NULL AND started_at_ms < ?2 \
    AND (started_at_ms, id) < (?4, ?5) AND (?6 & (1 << kind)) != 0 \
    AND (?8 = 0 OR verdict <> 3) \
    ORDER BY started_at_ms DESC, id DESC LIMIT ?7",
);

/// The filtered events of one camera, open and closed, newest first, in the order of the partial
/// index. ?1 camera, ?2 `to`, ?3 `from`, ?4 and ?5 the position, ?6 the kind mask, ?7 the row count.
pub(crate) const LIST_FILTERED_CAMERA: ReadSql = ReadSql(
    "SELECT id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms, \
    verdict, filter_reason FROM events INDEXED BY events_filtered \
    WHERE camera_id = ?1 AND verdict = 3 AND started_at_ms < ?2 \
    AND (ended_at_ms IS NULL OR ended_at_ms >= ?3) \
    AND (started_at_ms, id) < (?4, ?5) AND (?6 & (1 << kind)) != 0 \
    ORDER BY started_at_ms DESC, id DESC LIMIT ?7",
);

/// [`LIST_FILTERED_CAMERA`] over every camera, without its ?1. It reads the whole partial index
/// and sorts it: retention bounds that to at most 64 closed rows per camera.
pub(crate) const LIST_FILTERED_ALL: ReadSql = ReadSql(
    "SELECT id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms, \
    verdict, filter_reason FROM events INDEXED BY events_filtered \
    WHERE verdict = 3 AND started_at_ms < ?1 \
    AND (ended_at_ms IS NULL OR ended_at_ms >= ?2) \
    AND (started_at_ms, id) < (?3, ?4) AND (?5 & (1 << kind)) != 0 \
    ORDER BY started_at_ms DESC, id DESC LIMIT ?6",
);

/// ?1 the row count, ?2 the camera id to continue after (`''` for the start: no id is empty).
/// Every camera with events after it, by camera id, and its count.
pub(crate) const EVENT_COUNTS: ReadSql = ReadSql(
    "SELECT camera_id, n FROM event_counts WHERE n > 0 AND camera_id > ?2 \
    ORDER BY camera_id LIMIT ?1",
);

/// ?1 camera. The live count of one camera (a primary-key lookup); no row means 0.
pub(crate) const LIVE_EVENT_COUNT: ReadSql =
    ReadSql("SELECT n FROM event_counts WHERE camera_id = ?1");

/// ?1 camera. 1 when a closed event of the camera ended before its oldest segment starts (the
/// camera's segments are read here, per statement: 0 for a camera without segments).
pub(crate) const EVENTS_BEFORE_SEGMENT: ReadSql = ReadSql(
    "SELECT EXISTS (SELECT 1 FROM events WHERE camera_id = ?1 \
    AND started_at_ms < (SELECT MIN(started_at_ms) FROM segments WHERE camera_id = ?1) \
    AND ended_at_ms < (SELECT MIN(started_at_ms) FROM segments WHERE camera_id = ?1))",
);

/// 1 when any event is open.
pub(crate) const ANY_OPEN_EVENT: ReadSql = ReadSql(
    "SELECT EXISTS (SELECT 1 FROM events INDEXED BY events_open WHERE ended_at_ms IS NULL)",
);

/// ?1 camera. 1 when [`PRUNE_FILTERED`] would delete a row.
pub(crate) const EXCESS_FILTERED: ReadSql = ReadSql(
    "SELECT EXISTS (SELECT 1 FROM events INDEXED BY events_filtered \
    WHERE camera_id = ?1 AND verdict = 3 AND ended_at_ms IS NOT NULL LIMIT 1 OFFSET 20)",
);

/// Retention rule 0 (ADR 0017 section 6). ?1 camera, ?2 the row count: closed filtered rows of the
/// camera beyond its 20 newest, counted in this statement.
pub(crate) const PRUNE_FILTERED: &str = "DELETE FROM events WHERE id IN \
    (SELECT id FROM events INDEXED BY events_filtered \
    WHERE camera_id = ?1 AND verdict = 3 AND ended_at_ms IS NOT NULL \
    ORDER BY started_at_ms DESC, id DESC LIMIT ?2 OFFSET 20)";

/// Retention rule 1. ?1 camera, ?2 the row count. Closed rows that ended before the camera's oldest
/// segment starts, read in this statement (`ended < NULL` is false: a camera without segments is
/// not matched, and an open row never is).
pub(crate) const PRUNE_BEFORE_SEGMENT: &str = "DELETE FROM events WHERE id IN \
    (SELECT id FROM events WHERE camera_id = ?1 \
    AND started_at_ms < (SELECT MIN(started_at_ms) FROM segments WHERE camera_id = ?1) \
    AND ended_at_ms < (SELECT MIN(started_at_ms) FROM segments WHERE camera_id = ?1) \
    ORDER BY started_at_ms, id LIMIT ?2)";

/// Retention rules 2 and 3. ?1 camera, ?2 the row count: the oldest closed rows of the camera.
pub(crate) const PRUNE_OLDEST_CLOSED: &str = "DELETE FROM events WHERE id IN \
    (SELECT id FROM events WHERE camera_id = ?1 AND ended_at_ms IS NOT NULL \
    ORDER BY started_at_ms, id LIMIT ?2)";

/// Brings every counter row to the real `COUNT(*)`: inserts the missing ones, corrects the wrong
/// ones. The `WHERE 1` keeps the parser from reading `ON` as a join.
pub(crate) const REPAIR_COUNTS_UPSERT: &str = "INSERT INTO event_counts (camera_id, n) \
    SELECT camera_id, COUNT(*) FROM events WHERE 1 GROUP BY camera_id \
    ON CONFLICT (camera_id) DO UPDATE SET n = excluded.n WHERE event_counts.n != excluded.n";

/// A counter row of a camera that has no event must be 0 (the delete trigger leaves it at 0).
pub(crate) const REPAIR_COUNTS_ZERO: &str = "UPDATE event_counts SET n = 0 \
    WHERE n != 0 AND camera_id NOT IN (SELECT camera_id FROM events)";

// Open and migration statements.
pub(crate) const GET_APP_ID: ReadSql = ReadSql("PRAGMA application_id");
pub(crate) const USER_VERSION: ReadSql = ReadSql("PRAGMA user_version");
pub(crate) const OBJECT_COUNT: ReadSql = ReadSql("SELECT count(*) FROM sqlite_master");
/// Creation bootstrap: sets the `application_id` (must equal `open::APPLICATION_ID`; a test
/// checks) and creates `index_meta` with the random instance id, in one transaction.
pub(crate) const BOOTSTRAP: &str = include_str!("../migrations/000_bootstrap.sql");
/// Run by [`write_tx`] at the end of every write transaction: it rewrites the page that holds the
/// instance id, so every non-empty `-wal` this crate writes carries that page and a replayed
/// foreign `-wal` always shows the foreign id.
pub(crate) const BUMP_GENERATION: &str =
    "UPDATE index_meta SET generation = generation + 1 WHERE id = 1";
pub(crate) const INSTANCE_ID: ReadSql = ReadSql("SELECT instance_id FROM index_meta WHERE id = 1");
pub(crate) const SET_WAL: &str = "PRAGMA journal_mode = WAL";
pub(crate) const SET_SYNC: &str = "PRAGMA synchronous = FULL";
pub(crate) const SET_FK: &str = "PRAGMA foreign_keys = ON";
/// For the migrations only; see `migrate::run`.
pub(crate) const CHECKS_OFF: &str = "PRAGMA ignore_check_constraints = ON";
pub(crate) const CHECKS_ON: &str = "PRAGMA ignore_check_constraints = OFF";
/// Must equal `open::JOURNAL_SIZE_LIMIT` (a test checks).
pub(crate) const SET_JOURNAL_LIMIT: &str = "PRAGMA journal_size_limit = 67108864";
pub(crate) const GET_SYNC: ReadSql = ReadSql("PRAGMA synchronous");
pub(crate) const GET_FK: ReadSql = ReadSql("PRAGMA foreign_keys");
pub(crate) const GET_JOURNAL_LIMIT: ReadSql = ReadSql("PRAGMA journal_size_limit");
pub(crate) const GET_BUSY: ReadSql = ReadSql("PRAGMA busy_timeout");
pub(crate) const SCHEMA_ROWS: ReadSql =
    ReadSql("SELECT type, name, tbl_name, sql FROM sqlite_master");
pub(crate) const INTEGRITY_CHECK: ReadSql = ReadSql("PRAGMA integrity_check(1)");

/// A read statement: a reviewed `SELECT` or getter pragma. The field and so the constructor are
/// private to this module, so only the constants above can be one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadSql(&'static str);

/// The database connection. The `rusqlite::Connection` is private to this module, so code
/// elsewhere cannot run SQL except through the functions below (see the module docs).
pub(crate) struct Db(Connection);

impl Db {
    /// Wraps a connection that was opened (and configured) by `open.rs` or `migrate.rs`.
    pub(crate) fn new(conn: Connection) -> Self {
        Self(conn)
    }

    /// The row id of the last insert on this connection.
    pub(crate) fn last_insert_rowid(&self) -> i64 {
        self.0.last_insert_rowid()
    }

    /// Sets the connection's busy timeout (the one scoped setter, `Index::with_busy_timeout`).
    pub(crate) fn set_busy_timeout(&self, timeout: std::time::Duration) -> Result<()> {
        self.0.busy_timeout(timeout)
    }
}

// The only places SQL text reaches `rusqlite`.

/// Prepares a read statement. Besides the [`ReadSql`] token (the pass-list), a statement that
/// SQLite does not call read-only, or that returns no column (transaction control, `ATTACH`,
/// setter pragmas that return nothing), is refused with `rusqlite::Error::InvalidQuery`, mapped
/// to [`IndexError::NotReadOnly`] by [`IndexError::sqlite`].
pub(crate) fn prepare(db: &Db, sql: impl Into<ReadSql>) -> Result<Statement<'_>> {
    let stmt = db.0.prepare(sql.into().0)?;
    if stmt.readonly() && stmt.column_count() > 0 {
        Ok(stmt)
    } else {
        Err(rusqlite::Error::InvalidQuery)
    }
}

/// A single-row read; the same refusals as [`prepare`].
pub(crate) fn query_row<T, P: Params>(
    db: &Db,
    sql: impl Into<ReadSql>,
    params: P,
    f: impl FnOnce(&Row<'_>) -> Result<T>,
) -> Result<T> {
    prepare(db, sql)?.query_row(params, f)
}

/// Runs a statement that is not index data: connection setup pragmas, the creation bootstrap
/// (rollback mode, before any WAL exists) and the in-memory reference schema. It does **not**
/// bump the generation. Data writes cannot use it: they need a [`WriteTx`]. Setup only.
pub(crate) fn execute_unversioned(db: &Db, sql: &'static str) -> Result<()> {
    db.0.execute_batch(sql)
}

/// [`execute_unversioned`] for the setup pragma that returns a row and writes (`journal_mode`,
/// `journal_size_limit`). Setup only.
pub(crate) fn query_row_unversioned<T>(
    db: &Db,
    sql: &'static str,
    f: impl FnOnce(&Row<'_>) -> Result<T>,
) -> Result<T> {
    db.0.query_row(sql, [], f)
}

/// The creation claim: `BEGIN IMMEDIATE`, `f`, then `COMMIT` if `f` returns `Some`; `None` or an
/// error rolls back. No generation bump: it is the creation of the file, before any WAL exists.
/// Setup only (`open::claim_new`).
pub(crate) fn unversioned_tx<T>(
    db: &mut Db,
    op: &'static str,
    f: impl FnOnce(&Db) -> std::result::Result<Option<T>, IndexError>,
) -> std::result::Result<Option<T>, IndexError> {
    let guard = Tx::begin(db, op)?;
    let Some(out) = f(guard.db)? else {
        return Ok(None);
    };
    guard.commit(op)?;
    Ok(Some(out))
}

/// An open `BEGIN IMMEDIATE` transaction, rolled back on drop unless committed.
struct Tx<'a> {
    db: &'a Db,
    open: bool,
}

impl<'a> Tx<'a> {
    fn begin(db: &'a Db, op: &'static str) -> std::result::Result<Self, IndexError> {
        db.0.execute_batch("BEGIN IMMEDIATE")
            .map_err(IndexError::sqlite(op))?;
        Ok(Self { db, open: true })
    }

    fn commit(mut self, op: &'static str) -> std::result::Result<(), IndexError> {
        self.db
            .0
            .execute_batch("COMMIT")
            .map_err(IndexError::sqlite(op))?;
        self.open = false;
        Ok(())
    }
}

impl Drop for Tx<'_> {
    fn drop(&mut self) {
        if self.open {
            // ERR-4: best effort; closing the connection rolls back too.
            let _ = self.db.0.execute_batch("ROLLBACK");
        }
    }
}

/// A write transaction opened by [`write_tx`]. It is the only way to run a data-changing
/// statement ([`write`](Self::write), [`write_batch`](Self::write_batch)): they take a
/// `&WriteTx`, which only [`write_tx`] can make, so a write cannot skip the generation bump.
pub(crate) struct WriteTx<'a> {
    db: &'a Db,
}

impl WriteTx<'_> {
    /// For reads inside the transaction (use [`prepare`] or [`query_row`] on it).
    pub(crate) fn read_conn(&self) -> &Db {
        self.db
    }

    /// Runs one data-changing statement. A statement SQLite calls read-only is refused with the
    /// [`IndexError::NotADataWrite`] sentinel. That **includes** transaction control (`COMMIT`,
    /// `END`, `ROLLBACK`, `BEGIN`, `SAVEPOINT`, `RELEASE`), which would end the transaction early
    /// (a write landing with no generation bump, and a closure error no longer rolling it back),
    /// and also `ATTACH`, `DETACH`, `REINDEX`, getter pragmas and pragmas such as
    /// `foreign_keys = ON`, `locking_mode` and `optimize`; a migration script may not use those.
    /// A statement that ends the transaction without being read-only (`INSERT OR ROLLBACK`, a
    /// trigger's `RAISE(ROLLBACK)`) is caught by the autocommit check: once the transaction is
    /// gone nothing further runs ([`IndexError::TransactionEnded`]).
    pub(crate) fn write<P: Params>(&self, sql: &'static str, params: P) -> Result<usize> {
        self.ensure_in_transaction()?;
        let mut stmt = self.db.0.prepare(sql)?;
        if stmt.readonly() {
            return Err(not_a_data_write());
        }
        let r = stmt.execute(params);
        drop(stmt);
        self.after_statement(r)
    }

    /// Runs a script of statements one by one, each checked like [`write`](Self::write) **before**
    /// it runs (a `COMMIT` in the middle of a script is refused, and the statements before it are
    /// rolled back with the transaction).
    pub(crate) fn write_batch(&self, sql: &'static str) -> Result<()> {
        use rusqlite::fallible_iterator::FallibleIterator as _;
        self.ensure_in_transaction()?;
        let mut batch = rusqlite::Batch::new(&self.db.0, sql);
        while let Some(mut stmt) = batch.next()? {
            if stmt.readonly() {
                return Err(not_a_data_write());
            }
            let r: Result<()> = (|| {
                let mut rows = stmt.query([])?;
                while rows.next()?.is_some() {}
                Ok(())
            })();
            drop(stmt);
            self.after_statement(r)?;
        }
        Ok(())
    }

    /// What a statement returned, after the transaction check. The statement's **own** error comes
    /// first: SQLite itself rolls the transaction back on `SQLITE_FULL`, `SQLITE_IOERR`,
    /// `SQLITE_NOMEM` and `SQLITE_INTERRUPT`, and that error (transient or not) is what the caller
    /// must see, not a permanent `TransactionEnded` (the recorder would quarantine a good
    /// segment). The one error that is a deliberate rollback is a trigger's `RAISE(ROLLBACK)`
    /// (extended code `SQLITE_CONSTRAINT_TRIGGER`), which is `TransactionEnded`. A statement that
    /// succeeded but left autocommit on (nothing else can) is `TransactionEnded`. Either way the
    /// next statement is refused by the check before it and the bump by the check before it.
    fn after_statement<T>(&self, r: Result<T>) -> Result<T> {
        match r {
            Err(e) => {
                let trigger_rollback = self.db.0.is_autocommit()
                    && matches!(
                        &e,
                        rusqlite::Error::SqliteFailure(f, _)
                            if f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER
                    );
                if trigger_rollback {
                    Err(rusqlite::Error::InvalidParameterName(
                        TRANSACTION_ENDED.to_owned(),
                    ))
                } else {
                    Err(e)
                }
            }
            Ok(v) => {
                self.ensure_in_transaction()?;
                Ok(v)
            }
        }
    }

    /// The transaction `write_tx` opened must still be open: a statement that ended it
    /// (`INSERT OR ROLLBACK`) must not be followed by a write that would autocommit unbumped.
    fn ensure_in_transaction(&self) -> Result<()> {
        if self.db.0.is_autocommit() {
            Err(rusqlite::Error::InvalidParameterName(
                TRANSACTION_ENDED.to_owned(),
            ))
        } else {
            Ok(())
        }
    }
}

const NOT_A_DATA_WRITE: &str = "wardenlens: not a data write";
const TRANSACTION_ENDED: &str = "wardenlens: transaction ended";

fn not_a_data_write() -> rusqlite::Error {
    rusqlite::Error::InvalidParameterName(NOT_A_DATA_WRITE.to_owned())
}

/// The write-side refusal of a read-only statement (the sentinel `write` and `write_batch` raise).
pub(crate) fn is_not_a_data_write(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::InvalidParameterName(m) if m == NOT_A_DATA_WRITE)
}

/// The sentinel raised when the write transaction was ended by a statement inside it.
pub(crate) fn is_transaction_ended(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::InvalidParameterName(m) if m == TRANSACTION_ENDED)
}

/// Why a write transaction failed.
pub(crate) enum TxError {
    /// Before its `COMMIT`: rolled back, nothing has changed.
    Before(IndexError),
    /// Its `COMMIT` failed: whether it is stored is not known.
    Commit(IndexError),
}

impl From<IndexError> for TxError {
    fn from(e: IndexError) -> Self {
        Self::Before(e)
    }
}

/// [`write_tx_told`] for a caller to whom every failure is the same.
pub(crate) fn write_tx_opt<T>(
    db: &mut Db,
    op: &'static str,
    f: impl FnOnce(&WriteTx<'_>) -> std::result::Result<Option<T>, IndexError>,
) -> std::result::Result<Option<T>, IndexError> {
    write_tx_told(db, op, f).map_err(|e| match e {
        TxError::Before(e) | TxError::Commit(e) => e,
    })
}

/// The one way to change the database after creation: `BEGIN IMMEDIATE`, `f`, the generation
/// bump, `COMMIT`. `f` returning `Ok(None)` or an error rolls everything back (no bump, no
/// frame). Every segment write and every migration step goes through here.
pub(crate) fn write_tx_told<T>(
    db: &mut Db,
    op: &'static str,
    f: impl FnOnce(&WriteTx<'_>) -> std::result::Result<Option<T>, IndexError>,
) -> std::result::Result<Option<T>, TxError> {
    let guard = Tx::begin(db, op)?;
    let out = {
        let w = WriteTx { db: guard.db };
        let Some(out) = f(&w)? else {
            return Ok(None);
        };
        // The closure may have ignored an error that ended the transaction: never bump or report
        // success for a transaction that is gone (`write` checks it too).
        w.ensure_in_transaction().map_err(IndexError::sqlite(op))?;
        w.write(BUMP_GENERATION, [])
            .map_err(IndexError::sqlite(op))?;
        out
    };
    guard.commit(op).map_err(TxError::Commit)?;
    Ok(Some(out))
}

/// [`write_tx_opt`] for a closure that always produces a value.
pub(crate) fn write_tx<T>(
    db: &mut Db,
    op: &'static str,
    f: impl FnOnce(&WriteTx<'_>) -> std::result::Result<T, IndexError>,
) -> std::result::Result<T, IndexError> {
    write_tx_opt(db, op, |w| f(w).map(Some))?.ok_or(IndexError::Sqlite { op, code: None })
}

// Test-only conveniences. They are after everything else because the `hygiene` scan stops at the
// first `#[cfg(test)]` line; production code cannot compile a call that relies on them.

#[cfg(test)]
impl ReadSql {
    /// The statement text.
    pub(crate) const fn text(self) -> &'static str {
        self.0
    }
}

/// A token for any literal, to prove the run-time checks of [`prepare`] on their
/// own. Production code cannot compile a call that relies on it.
#[cfg(test)]
impl From<&'static str> for ReadSql {
    fn from(text: &'static str) -> Self {
        Self(text)
    }
}

#[cfg(test)]
impl From<&&'static str> for ReadSql {
    fn from(text: &&'static str) -> Self {
        Self(text)
    }
}

/// Tests only: raw access to the connection, so a test can inspect what the crate wrote or build
/// a hostile fixture. Production code cannot compile a call that relies on it.
#[cfg(test)]
impl std::ops::Deref for Db {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.0
    }
}

/// Tests only: mutable raw access (to install a statement trace).
#[cfg(test)]
impl std::ops::DerefMut for Db {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.0
    }
}
