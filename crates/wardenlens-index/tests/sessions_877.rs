//! #877 (ADR 0020 sections 1 and 2): a login lasts while it is used. What a use, a start of the
//! service and a ninth login do to the stored rows, with every time given by the test.
#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "tests: a failed setup step is a test failure"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, MAX_SESSIONS_PER_USER, SessionDigest, SessionLimits, SessionRecord,
    SessionUse,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, UserId, Username};
use wardenlens_core::user_change::{Actor, LastAdmin, PasswordOrigin, UserChange, UserRef};
use wardenlens_index::{Index, OldSessions};

/// The command line without `--force`.
const HOST: Actor = Actor::CommandLine(LastAdmin::Keep);

const T0: i64 = 1_700_000_000_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
const D400: i64 = 400 * DAY;
const HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g";

struct Store {
    _dir: tempfile::TempDir,
    path: PathBuf,
    idx: Index,
    user: UserId,
}

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn dg(b: u8) -> SessionDigest {
    SessionDigest::from_bytes([b; 32])
}

fn name(s: &str) -> Username {
    Username::parse(s).unwrap()
}

fn raw(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

fn store() -> Store {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("index.db");
    let mut idx = Index::open(&path).unwrap();
    let user = add(&mut idx, "alice");
    Store {
        _dir: dir,
        path,
        idx,
        user,
    }
}

fn add(idx: &mut Index, user: &str) -> UserId {
    idx.add_user(
        &HOST,
        &wardenlens_core::auth_store::NewUser {
            name: name(user),
            role: Role::Viewer,
            password_hash: PasswordHash::new(HASH).unwrap(),
            now: at(T0),
            password_origin: PasswordOrigin::Chosen,
        },
    )
    .unwrap()
}

impl Store {
    fn log_in(&mut self, user: UserId, d: u8, now: i64, limits: &SessionLimits) {
        let login = LoginInsert {
            session: SessionRecord::start(dg(d), user, at(now), limits).unwrap(),
            expected_password_changed_at: at(T0),
            revoke: None,
        };
        assert_eq!(
            self.idx.insert_session_for_login(&login, at(now)).unwrap(),
            InsertOutcome::Inserted
        );
    }

    /// A request at `now`: what the API writes for it.
    fn use_it(&mut self, d: u8, now: i64, limits: &SessionLimits) {
        let row = self.idx.find_session(&dg(d)).unwrap().unwrap();
        let usage = row.used_at(at(now), limits).unwrap();
        self.idx.flush_sessions_last_seen(&[usage]).unwrap();
    }

    /// `(last_seen, expires_at)` relative to `T0`; `None` when the row is gone.
    fn times(&self, d: u8) -> Option<(i64, i64)> {
        self.idx
            .find_session(&dg(d))
            .unwrap()
            .map(|r| (r.last_seen.as_i64() - T0, r.expires_at.as_i64() - T0))
    }

    /// A row as given, times relative to `T0`.
    fn row(&self, d: u8, created: i64, last_seen: i64, expires: i64) {
        raw(&self.path)
            .execute(
                "INSERT INTO sessions VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    [d; 32].as_slice(),
                    self.user.get(),
                    T0 + created,
                    T0 + last_seen,
                    T0 + expires
                ],
            )
            .unwrap();
    }
}

fn limits(idle_secs: u64, absolute_secs: u64) -> SessionLimits {
    SessionLimits::new(idle_secs, absolute_secs).unwrap()
}

// ---- a use ----

#[test]
fn a_use_moves_the_last_use_and_the_end_together_up_to_the_absolute_limit() {
    let mut s = store();
    let user = s.user;
    s.log_in(user, 1, T0, &SessionLimits::DEFAULT);
    assert_eq!(s.times(1), Some((0, D400)));
    s.use_it(1, T0 + 399 * DAY, &SessionLimits::DEFAULT);
    assert_eq!(s.times(1), Some((399 * DAY, 799 * DAY)));
    let bounded = limits(43_200, 604_800);
    s.log_in(user, 2, T0, &bounded);
    for now in [11 * HOUR, 22 * HOUR] {
        s.use_it(2, T0 + now, &bounded);
        assert_eq!(s.times(2), Some((now, now + 12 * HOUR)));
    }
    s.row(3, 0, 7 * DAY - HOUR, 7 * DAY - 1);
    s.use_it(3, T0 + 7 * DAY - 2, &bounded);
    assert_eq!(s.times(3), Some((7 * DAY - 2, 7 * DAY)));
}

/// Two tabs: their writes can arrive in any order, and the later use wins.
#[test]
fn two_uses_at_once_leave_the_later_one_whatever_order_they_arrive_in() {
    for order in [[70_000, 70_005], [70_005, 70_000]] {
        let mut s = store();
        let user = s.user;
        s.log_in(user, 1, T0, &SessionLimits::DEFAULT);
        // Both requests read the row before either wrote.
        let row = s.idx.find_session(&dg(1)).unwrap().unwrap();
        for now in order {
            let usage = row.used_at(at(T0 + now), &SessionLimits::DEFAULT).unwrap();
            s.idx.flush_sessions_last_seen(&[usage]).unwrap();
        }
        assert_eq!(s.times(1), Some((70_005, 70_005 + D400)), "{order:?}");
    }
}

/// The clock jumps: a use never moves the times back, and one at or past the end (the clock
/// jumped over it) does not bring the session back.
#[test]
fn a_use_before_the_last_one_or_past_the_end_changes_nothing() {
    let end = 12 * HOUR;
    for (now, renewed) in [
        (-DAY, false),
        (HOUR - 1, false),
        (HOUR, false),
        (HOUR + 1, true),
        (end - 1, true),
        (end, false),
        (end + 1, false),
        (D400, false),
    ] {
        let mut s = store();
        s.row(1, 0, HOUR, end);
        s.idx
            .flush_sessions_last_seen(&[SessionUse {
                digest: dg(1),
                at: at(T0 + now),
                ends_at: at(T0 + now + D400),
            }])
            .unwrap();
        let want = if renewed {
            (now, now + D400)
        } else {
            (HOUR, end)
        };
        assert_eq!(s.times(1), Some(want), "{now}");
    }
}

/// Everything that ends a session, with a request in flight that read the row before: its write
/// comes last and must not bring the session back.
#[test]
fn a_use_in_flight_never_brings_an_ended_session_back() {
    type End = fn(&mut Store);
    let ends: [(&str, End); 7] = [
        ("logout", |s| {
            assert!(s.idx.delete_session(&dg(1)).unwrap());
        }),
        ("password change", |s| {
            s.idx
                .change_user(
                    &HOST,
                    &UserRef::Name(name("alice")),
                    &UserChange::Password {
                        hash: PasswordHash::new(HASH).unwrap(),
                        origin: PasswordOrigin::Chosen,
                    },
                    at(T0),
                )
                .unwrap();
        }),
        ("role change", |s| {
            s.idx
                .change_user(
                    &HOST,
                    &UserRef::Name(name("alice")),
                    &UserChange::Role(Role::Admin),
                    at(T0),
                )
                .unwrap();
        }),
        ("disable", |s| {
            s.idx
                .change_user(
                    &HOST,
                    &UserRef::Name(name("alice")),
                    &UserChange::Disable,
                    at(T0),
                )
                .unwrap();
        }),
        ("delete", |s| {
            s.idx
                .change_user(
                    &HOST,
                    &UserRef::Name(name("alice")),
                    &UserChange::Delete,
                    at(T0),
                )
                .unwrap();
        }),
        ("eviction", |s| {
            let user = s.user;
            for d in 2..=9 {
                s.log_in(user, d, T0 + i64::from(d), &SessionLimits::DEFAULT);
            }
        }),
        ("a start with shorter limits", |s| {
            s.idx
                .apply_session_limits(
                    Some(at(T0 + HOUR)),
                    &limits(600, 0),
                    OldSessions::AsConfigured,
                )
                .unwrap();
        }),
    ];
    for (what, end) in ends {
        let mut s = store();
        let user = s.user;
        s.log_in(user, 1, T0, &SessionLimits::DEFAULT);
        let row = s.idx.find_session(&dg(1)).unwrap().unwrap();
        let usage = row
            .used_at(at(T0 + 2 * HOUR), &SessionLimits::DEFAULT)
            .unwrap();
        end(&mut s);
        s.idx.flush_sessions_last_seen(&[usage]).unwrap();
        assert_eq!(s.times(1), None, "{what}");
    }
}

// ---- the ninth login ----

#[test]
fn a_ninth_login_ends_the_least_recently_used_session_of_that_user_only() {
    let mut s = store();
    let (user, bob) = (s.user, add(&mut s.idx, "bob"));
    let l = SessionLimits::DEFAULT;
    s.log_in(bob, 100, T0 - DAY, &l);
    for d in 1..=8 {
        s.log_in(user, d, T0 + i64::from(d), &l);
    }
    // The first login is the tablet on the wall: in use. The third is used too.
    s.use_it(1, T0 + HOUR, &l);
    s.use_it(3, T0 + HOUR, &l);
    s.log_in(user, 9, T0 + 2 * HOUR, &l);
    assert_eq!(s.times(2), None, "the least recently used one");
    for d in [1, 3, 4, 5, 6, 7, 8, 9, 100] {
        assert!(s.times(d).is_some(), "{d}");
    }
    s.log_in(user, 10, T0 + 3 * HOUR, &l);
    assert_eq!(s.times(4), None, "the next one in that order");
    assert!(s.times(1).is_some());
}

#[test]
fn of_equally_old_sessions_the_older_row_goes_and_never_the_new_one() {
    let mut s = store();
    let user = s.user;
    let l = SessionLimits::DEFAULT;
    let per = u8::try_from(MAX_SESSIONS_PER_USER).unwrap();
    // Digests against the row order, so an order by digest would choose another one.
    for d in (1..=per).rev() {
        s.log_in(user, d, T0, &l);
    }
    // The clock jumped back: the new session has the oldest last use of all.
    s.log_in(user, 50, T0 - DAY, &l);
    assert_eq!(s.times(per), None, "the first row");
    for d in (1..per).chain([50]) {
        assert!(s.times(d).is_some(), "{d}");
    }
}

// ---- a start of the service ----

/// When the starts of the tables below happen, relative to `T0`.
const START: i64 = 3 * DAY;
const WEEK: i64 = 7 * DAY;
const H12: i64 = 12 * HOUR;

/// `(created, last_seen, expires)` relative to `T0`, and the end after the start: `None` for a
/// deleted row.
type StartRow = ((i64, i64, i64), Option<i64>);

fn check_start(limits: &SessionLimits, old: OldSessions, rows: &[StartRow]) {
    for &((created, seen, expires), want) in rows {
        let mut s = store();
        s.row(1, created, seen, expires);
        let removed = s
            .idx
            .apply_session_limits(Some(at(T0 + START)), limits, old)
            .unwrap();
        let label = format!("{limits:?}: {created} {seen} {expires}");
        assert_eq!(s.times(1), want.map(|end| (seen, end)), "{label}");
        assert_eq!(removed, u64::from(want.is_none()), "{label}");
    }
}

/// ACCEPTANCE: every kind of row that a start can meet when no limit is configured.
#[test]
fn a_start_with_the_defaults_ends_only_old_rows_past_12_hours_and_ended_ones() {
    let rows = [
        // The former defaults: the 12 h without use that had passed still count.
        ((0, START - H12 + 1, WEEK), Some(WEEK)),
        ((0, START - H12, WEEK), None),
        ((0, 0, WEEK), None),
        ((START - WEEK, START - 1, START), None),
        // A row of the new version, unused for longer than 12 h, is not an old one.
        ((0, 0, D400), Some(D400)),
        ((0, 0, WEEK - 1), Some(WEEK - 1)),
        ((0, 0, WEEK + 1), Some(WEEK + 1)),
        // A longer limit raises nothing: only the next use does.
        ((0, START, START + 1), Some(START + 1)),
        ((0, START - 1, START), None),
    ];
    check_start(
        &SessionLimits::DEFAULT,
        OldSessions::EndByOldDefaults,
        &rows,
    );
}

/// ACCEPTANCE: configured limits apply to the old and the new rows alike.
#[test]
fn a_start_with_configured_limits_shortens_every_row_to_them() {
    let check = |idle, absolute, rows: &[StartRow]| {
        check_start(&limits(idle, absolute), OldSessions::AsConfigured, rows);
    };
    check(86_400, 0, &[((0, 0, WEEK), None)]);
    let idle_3_days = [
        ((0, 0, WEEK), None),
        ((0, 1, WEEK), Some(START + 1)),
        ((0, 1, D400), Some(START + 1)),
    ];
    check(259_200, 0, &idle_3_days);
    // Only an absolute limit: the residual of ADR 0020, an old row lives until it.
    check(604_800, 604_800, &[((0, 0, WEEK), Some(WEEK))]);
    let used_now = [((0, START, D400), Some(START + HOUR))];
    check(3_600, 345_600, &used_now);
    let absolute_3_days = [
        ((0, START, D400), None),
        ((1, START, D400), Some(START + 1)),
    ];
    check(3_600, 259_200, &absolute_3_days);
    // The explicit former defaults keep their meaning.
    let former = [
        ((0, START - H12, WEEK), None),
        ((0, START - 1, WEEK), Some(START - 1 + H12)),
    ];
    check(43_200, 604_800, &former);
}

/// A second start changes nothing more, and the counts are those of both deletes.
#[test]
fn a_start_counts_what_it_removed_and_a_second_one_removes_nothing() {
    let mut s = store();
    s.row(1, 0, 0, 7 * DAY); // ended by the former idle default
    s.row(2, 0, DAY, DAY + 1); // ended
    s.row(3, 0, 0, D400);
    let start = |s: &mut Store| {
        s.idx
            .apply_session_limits(
                Some(at(T0 + 3 * DAY)),
                &SessionLimits::DEFAULT,
                OldSessions::EndByOldDefaults,
            )
            .unwrap()
    };
    assert_eq!(start(&mut s), 2);
    assert_eq!(start(&mut s), 0);
    assert_eq!(s.times(3), Some((0, D400)));
}

/// A start on a disk where nothing can be written: it works while there is nothing to change, and
/// it moves no generation. A trigger that refuses the bump of every commit stands for the disk.
#[test]
fn a_start_with_nothing_to_change_commits_nothing_and_works_on_a_full_disk() {
    let generation = |s: &Store| -> i64 {
        raw(&s.path)
            .query_row("SELECT generation FROM index_meta", [], |r| r.get(0))
            .unwrap()
    };
    let default = SessionLimits::DEFAULT;
    let now = Some(at(T0 + START));
    // The last use and the end of the session, if there is one, and whether the start changes it.
    for (limits, now, row, changes) in [
        (default, now, None, false),
        (default, now, Some((0, D400)), false),
        (default, now, Some((0, WEEK)), true), // ended by the former defaults
        (default, now, Some((0, DAY)), true),  // ended
        // Without a clock nothing is deleted: only the idle or only the absolute limit lowers.
        (limits(86_400, 0), None, Some((0, DAY + 1)), true),
        (limits(86_400, 86_400), None, Some((HOUR, DAY + HOUR)), true),
        (limits(86_400, 86_400), None, Some((HOUR, DAY)), false),
    ] {
        let label = format!("{limits:?} {row:?}");
        let mut s = store();
        if let Some((seen, end)) = row {
            s.row(1, 0, seen, end);
        }
        let start = |s: &mut Store| {
            let old = OldSessions::EndByOldDefaults;
            s.idx.apply_session_limits(now, &limits, old)
        };
        let before = generation(&s);
        raw(&s.path)
            .execute_batch(
                "CREATE TRIGGER full BEFORE UPDATE ON index_meta \
                 BEGIN SELECT RAISE(ABORT, 'full'); END",
            )
            .unwrap();
        assert_eq!(start(&mut s).is_err(), changes, "{label}");
        assert_eq!(s.times(1), row, "{label}: rolled back");
        raw(&s.path).execute_batch("DROP TRIGGER full").unwrap();
        start(&mut s).unwrap();
        let moved = generation(&s) - before;
        assert_eq!(moved, i64::from(changes), "{label}");
    }
}

/// Without a usable clock nothing is known to have ended, but a shorter setting still counts.
#[test]
fn a_start_without_a_clock_only_lowers() {
    let mut s = store();
    s.row(1, 0, 0, 7 * DAY);
    s.row(2, 0, 0, 1);
    s.row(3, 0, HOUR, D400);
    let removed = s
        .idx
        .apply_session_limits(
            None,
            &limits(86_400, 172_800),
            OldSessions::EndByOldDefaults,
        )
        .unwrap();
    assert_eq!(removed, 0);
    assert_eq!(s.times(1), Some((0, DAY)));
    assert_eq!(s.times(2), Some((0, 1)));
    assert_eq!(s.times(3), Some((HOUR, DAY + HOUR)));
}

/// ACCEPTANCE: a session from before the update lives on, and its next use gives it the new life.
#[test]
fn a_session_from_before_the_update_gets_the_new_life_at_its_next_use() {
    let mut s = store();
    s.row(1, 0, 6 * DAY, 7 * DAY);
    s.idx
        .apply_session_limits(
            Some(at(T0 + 6 * DAY + HOUR)),
            &SessionLimits::DEFAULT,
            OldSessions::EndByOldDefaults,
        )
        .unwrap();
    s.use_it(1, T0 + 6 * DAY + 2 * HOUR, &SessionLimits::DEFAULT);
    let end = 6 * DAY + 2 * HOUR + D400;
    assert_eq!(s.times(1), Some((6 * DAY + 2 * HOUR, end)));
}

/// Going back a version (ADR 0020 section 11): the previous code reads the same columns and ends
/// a session at `now >= expires_at` or `now >= last_seen + 12 h`. On a row of this version its
/// 12 h without use still work and its 7 days do not.
#[test]
fn the_previous_version_still_ends_a_new_row_after_12_hours_without_use() {
    let mut s = store();
    let user = s.user;
    s.log_in(user, 1, T0, &SessionLimits::DEFAULT);
    s.use_it(1, T0 + 8 * DAY, &SessionLimits::DEFAULT);
    let (seen, expires): (i64, i64) = raw(&s.path)
        .query_row(
            "SELECT last_seen_ms, expires_at_ms FROM sessions WHERE digest = ?1",
            [[1u8; 32].as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let old_says_ended = |now: i64| now >= expires || now >= seen + 12 * HOUR;
    let last_use = T0 + 8 * DAY;
    assert!(
        !old_says_ended(last_use + 12 * HOUR - 1),
        "8 days after the login"
    );
    assert!(old_says_ended(last_use + 12 * HOUR));
}
