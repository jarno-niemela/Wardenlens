//! #877 adversary: the stored sessions against a naive model of ADR 0020 sections 1 and 2, over
//! long random histories (logins, uses, uses still in flight, every way a session ends, starts
//! with random limits, a clock that jumps both ways), and the start step on odd rows. Every time
//! is given by the test.
#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "tests: a failed setup step is a test failure"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use proptest::prelude::*;
use proptest::test_runner::{RngAlgorithm, TestRng, TestRunner};
use rusqlite::Connection;
use wardenlens_core::auth_store::NewUser;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionLimits, SessionRecord, SessionUse,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, UserId, Username};
use wardenlens_core::user_change::{Actor, LastAdmin, PasswordOrigin, UserChange, UserRef};
use wardenlens_index::{Index, OldSessions};

/// The command line with `--force`: these tests are not about the last admin.
const HOST: Actor = Actor::CommandLine(LastAdmin::MayGo);

const T0: i64 = 1_700_000_000_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;
const D400: i64 = 400 * DAY;
const HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g";
const NAMES: [&str; 2] = ["alice", "bob"];

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn dg(n: u32) -> SessionDigest {
    let mut b = [0u8; 32];
    // Against the insertion order, so an order by digest would differ from the row order.
    b[..4].copy_from_slice(&(u32::MAX - n).to_be_bytes());
    SessionDigest::from_bytes(b)
}

fn name(s: &str) -> Username {
    Username::parse(s).unwrap()
}

struct Db {
    _dir: tempfile::TempDir,
    path: PathBuf,
    idx: Index,
    users: Vec<UserId>,
}

fn db() -> Db {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("index.db");
    let mut idx = Index::open(&path).unwrap();
    let users = NAMES
        .iter()
        .map(|n| {
            idx.add_user(
                &HOST,
                &NewUser {
                    name: name(n),
                    role: Role::Viewer,
                    password_hash: PasswordHash::new(HASH).unwrap(),
                    now: at(T0 - DAY),
                    password_origin: PasswordOrigin::Chosen,
                },
            )
            .unwrap()
        })
        .collect();
    Db {
        _dir: dir,
        path,
        idx,
        users,
    }
}

impl Db {
    fn raw(&self, n: u32, created: i64, seen: i64, expires: i64) {
        Connection::open(&self.path)
            .unwrap()
            .execute(
                "INSERT INTO sessions VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    dg(n).as_bytes().as_slice(),
                    self.users[0].get(),
                    created,
                    seen,
                    expires
                ],
            )
            .unwrap();
    }

    /// `(created, last_seen, expires)` as stored, whatever is in the row.
    fn stored(&self, n: u32) -> Option<(i64, i64, i64)> {
        Connection::open(&self.path)
            .unwrap()
            .query_row(
                "SELECT created_at_ms, last_seen_ms, expires_at_ms FROM sessions WHERE digest = ?1",
                [dg(n).as_bytes().as_slice()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok()
    }
}

// ---- the model ----

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    n: u32,
    user: usize,
    created: i64,
    seen: i64,
    ends: i64,
}

#[derive(Debug, Clone, Copy)]
struct Lim {
    idle: i64,
    absolute: Option<i64>,
    unset: bool,
}

impl Lim {
    fn end(self, created: i64, seen: i64) -> i64 {
        let idle = seen + self.idle;
        self.absolute.map_or(idle, |a| idle.min(created + a))
    }

    fn core(self) -> SessionLimits {
        let secs = |ms: i64| u64::try_from(ms / 1000).unwrap();
        SessionLimits::new(secs(self.idle), self.absolute.map_or(0, secs)).unwrap()
    }

    fn old(self) -> OldSessions {
        if self.unset {
            OldSessions::EndByOldDefaults
        } else {
            OldSessions::AsConfigured
        }
    }
}

const LIMITS: [Lim; 6] = [
    Lim {
        idle: D400,
        absolute: None,
        unset: true,
    },
    Lim {
        idle: 12 * HOUR,
        absolute: Some(WEEK),
        unset: false,
    },
    Lim {
        idle: 10 * MIN,
        absolute: None,
        unset: false,
    },
    Lim {
        idle: WEEK,
        absolute: Some(WEEK),
        unset: false,
    },
    Lim {
        idle: HOUR,
        absolute: Some(HOUR),
        unset: false,
    },
    Lim {
        idle: D400,
        absolute: Some(D400),
        unset: false,
    },
];

#[derive(Debug, Clone)]
enum Op {
    Clock(i64),
    /// User, session to revoke, and whether the row is one of the version before (12 h and 7 days).
    Login(usize, Option<usize>, bool),
    /// A request: reads the row, and writes when the last use is 60 s old.
    Use(usize),
    /// A request that has read the row and not written yet; the write comes at `Land`.
    Begin(usize),
    Land(usize),
    Logout(usize),
    Password(usize),
    Role(usize, bool),
    Restart(usize),
}

fn op() -> impl Strategy<Value = Op> {
    let step = prop_oneof![
        12 => 1i64..5 * MIN,
        4 => MIN..20 * HOUR,
        1 => DAY..30 * DAY,
        1 => -2 * DAY..0,
        1 => Just(D400),
    ];
    prop_oneof![
        8 => step.prop_map(Op::Clock),
        16 => (0..2usize, proptest::option::weighted(0.1, 0..12usize), any::<bool>()).prop_map(|(u, r, o)| Op::Login(u, r, o)),
        8 => (0..16usize).prop_map(Op::Use),
        4 => (0..16usize).prop_map(Op::Begin),
        4 => (0..4usize).prop_map(Op::Land),
        1 => (0..16usize).prop_map(Op::Logout),
        1 => (0..2usize).prop_map(Op::Password),
        1 => (0..2usize, any::<bool>()).prop_map(|(u, a)| Op::Role(u, a)),
        2 => prop_oneof![Just(0), 0..LIMITS.len()].prop_map(Op::Restart),
    ]
}

struct World {
    reader: Connection,
    db: Db,
    now: i64,
    lim: Lim,
    rows: Vec<Row>,
    roles: [Role; 2],
    flight: Vec<(u32, SessionUse)>,
    next: u32,
    /// Evictions, uses that landed on a missing session, rows ended as old ones, rows lowered.
    hits: [u32; 4],
}

impl World {
    fn new() -> Self {
        let db = db();
        Self {
            reader: Connection::open(&db.path).unwrap(),
            db,
            now: T0,
            lim: LIMITS[0],
            rows: Vec::new(),
            roles: [Role::Viewer; 2],
            flight: Vec::new(),
            next: 0,
            hits: [0; 4],
        }
    }

    fn pick(&self, i: usize) -> Option<Row> {
        (!self.rows.is_empty()).then(|| self.rows[i % self.rows.len()].clone())
    }

    fn write_model(&mut self, n: u32, at: i64, ends: i64) {
        for r in self.rows.iter_mut().filter(|r| r.n == n) {
            if r.seen < at && at < r.ends {
                r.seen = at;
                r.ends = ends;
            }
        }
    }

    /// What the API does before the write: `None` for an ended session or a recent use.
    fn begin(&self, i: usize) -> Option<(u32, SessionUse)> {
        let row = self.pick(i)?;
        let rec = self.db.idx.find_session(&dg(row.n)).unwrap().unwrap();
        assert_eq!(rec.has_ended(at(self.now)), self.now >= row.ends);
        if self.now >= row.ends || self.now - row.seen < MIN {
            return None;
        }
        let usage = rec.used_at(at(self.now), &self.lim.core()).unwrap();
        assert_eq!(usage.ends_at.as_i64(), self.lim.end(row.created, self.now));
        Some((row.n, usage))
    }

    fn land(&mut self, n: u32, usage: &SessionUse) {
        self.db
            .idx
            .flush_sessions_last_seen(std::slice::from_ref(usage))
            .unwrap();
        self.hits[1] += u32::from(!self.rows.iter().any(|r| r.n == n));
        self.write_model(n, usage.at.as_i64(), usage.ends_at.as_i64());
    }

    fn login(&mut self, user: usize, revoke: Option<usize>, old: bool) {
        self.next += 1;
        let n = self.next;
        let revoke = revoke.and_then(|i| self.pick(i)).map(|r| r.n);
        let id = self.db.users[user];
        let changed = self.db.idx.find_user(id).unwrap().unwrap();
        let mut session = SessionRecord::start(dg(n), id, at(self.now), &self.lim.core()).unwrap();
        // Only under the defaults, so a row never passes the limits in force.
        let old = old && self.lim.unset;
        if old {
            session.expires_at = at(self.now + WEEK);
        }
        let login = LoginInsert {
            session,
            expected_password_changed_at: changed.password_changed_at,
            revoke: revoke.map(dg),
        };
        let done = self
            .db
            .idx
            .insert_session_for_login(&login, at(self.now))
            .unwrap();
        assert_eq!(done, InsertOutcome::Inserted);
        let now = self.now;
        self.rows.retain(|r| now < r.ends && Some(r.n) != revoke);
        while self.rows.iter().filter(|r| r.user == user).count() > 7 {
            let old = self
                .rows
                .iter()
                .filter(|r| r.user == user)
                .min_by_key(|r| (r.seen, r.n))
                .unwrap()
                .n;
            self.rows.retain(|r| r.n != old);
            self.hits[0] += 1;
        }
        self.rows.push(Row {
            n,
            user,
            created: now,
            seen: now,
            ends: if old {
                now + WEEK
            } else {
                self.lim.end(now, now)
            },
        });
    }

    fn restart(&mut self, i: usize) {
        self.flight.clear();
        self.lim = LIMITS[i];
        let before = self.rows.len();
        let now = self.now;
        if self.lim.unset {
            self.rows
                .retain(|r| !(r.ends == r.created + WEEK && r.seen + 12 * HOUR <= now));
        }
        self.hits[2] += u32::from(self.rows.len() < before);
        for r in &mut self.rows {
            let end = self.lim.end(r.created, r.seen);
            self.hits[3] += u32::from(end < r.ends);
            r.ends = r.ends.min(end);
        }
        self.rows.retain(|r| now < r.ends);
        let removed = self
            .db
            .idx
            .apply_session_limits(Some(at(now)), &self.lim.core(), self.lim.old())
            .unwrap();
        assert_eq!(removed, u64::try_from(before - self.rows.len()).unwrap());
    }

    fn step(&mut self, op: &Op) {
        match *op {
            Op::Clock(d) => self.now = (self.now + d).clamp(T0 - 60 * DAY, T0 + 20_000 * DAY),
            Op::Login(u, r, old) => self.login(u, r, old),
            Op::Use(i) => {
                if let Some((n, usage)) = self.begin(i) {
                    self.land(n, &usage);
                }
            }
            Op::Begin(i) => self.flight.extend(self.begin(i)),
            Op::Land(i) => {
                if !self.flight.is_empty() {
                    let (n, usage) = self.flight.remove(i % self.flight.len());
                    self.land(n, &usage);
                }
            }
            Op::Logout(i) => {
                if let Some(r) = self.pick(i) {
                    assert!(self.db.idx.delete_session(&dg(r.n)).unwrap());
                    self.rows.retain(|x| x.n != r.n);
                }
            }
            Op::Password(u) => {
                self.db
                    .idx
                    .change_user(
                        &HOST,
                        &UserRef::Name(name(NAMES[u])),
                        &UserChange::Password {
                            hash: PasswordHash::new(HASH).unwrap(),
                            origin: PasswordOrigin::Chosen,
                        },
                        at(self.now),
                    )
                    .unwrap();
                self.rows.retain(|r| r.user != u);
            }
            Op::Role(u, admin) => {
                let role = if admin { Role::Admin } else { Role::Viewer };
                self.db
                    .idx
                    .change_user(
                        &HOST,
                        &UserRef::Name(name(NAMES[u])),
                        &UserChange::Role(role),
                        at(T0),
                    )
                    .unwrap();
                if role != self.roles[u] {
                    self.rows.retain(|r| r.user != u);
                    self.roles[u] = role;
                }
            }
            Op::Restart(i) => self.restart(i),
        }
    }

    fn check(&self) {
        let mut stmt = self
            .reader
            .prepare(
                "SELECT digest, user_id, created_at_ms, last_seen_ms, expires_at_ms FROM sessions \
                 ORDER BY digest DESC",
            )
            .unwrap();
        let got: Vec<Row> = stmt
            .query_map([], |r| {
                let digest: Vec<u8> = r.get(0)?;
                let user: i64 = r.get(1)?;
                Ok(Row {
                    n: u32::MAX - u32::from_be_bytes(digest[..4].try_into().unwrap()),
                    user: self.db.users.iter().position(|u| u.get() == user).unwrap(),
                    created: r.get(2)?,
                    seen: r.get(3)?,
                    ends: r.get(4)?,
                })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        // Both in the order of the logins.
        assert_eq!(got, self.rows);
        for r in &self.rows {
            assert!(
                r.ends <= self.lim.end(r.created, r.seen),
                "{r:?} {:?}",
                self.lim
            );
        }
    }
}

/// Every history leaves exactly the sessions and times of the model: nothing ended comes back,
/// nothing in use ends early, no end passes the limits in force, the right one is evicted.
#[test]
fn any_history_leaves_the_sessions_the_design_says() {
    let config = ProptestConfig {
        cases: 48,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    let hits = std::cell::RefCell::new([0u32; 4]);
    TestRunner::new_with_rng(config, TestRng::deterministic_rng(RngAlgorithm::ChaCha))
        .run(&proptest::collection::vec(op(), 1..160), |ops| {
            let mut w = World::new();
            for op in &ops {
                w.step(op);
                w.check();
            }
            for (sum, n) in hits.borrow_mut().iter_mut().zip(w.hits) {
                *sum += n;
            }
            Ok(())
        })
        .unwrap();
    let hits = hits.into_inner();
    assert!(
        hits.iter().all(|n| *n > 0),
        "a branch was never reached: {hits:?}"
    );
}

// ---- the start step on odd rows ----

/// Rows no version writes must not make the start fail, since that would disable every login: the
/// column type is strict, so an overflowing sum would be an error and not a wrong value.
#[test]
fn a_start_survives_rows_with_times_at_the_ends_of_the_integer_range() {
    let odd = [i64::MIN, -1, 0, T0, i64::MAX - D400, i64::MAX - 1, i64::MAX];
    for lim in LIMITS {
        for now in [None, Some(at(T0 + HOUR))] {
            let mut d = db();
            d.raw(1, T0 + HOUR - 1, T0 + HOUR - 1, T0 + 2 * HOUR);
            let mut n = 1;
            for created in odd {
                for seen in odd {
                    for expires in odd {
                        n += 1;
                        d.raw(n, created, seen, expires);
                    }
                }
            }
            let before: Vec<_> = (1..=n).map(|i| d.stored(i).unwrap()).collect();
            d.idx
                .apply_session_limits(now, &lim.core(), lim.old())
                .unwrap();
            for (i, old) in (1..=n).zip(before) {
                if let Some(new) = d.stored(i) {
                    assert_eq!((new.0, new.1), (old.0, old.1));
                    assert!(new.2 <= old.2, "raised {old:?} to {new:?}");
                    let idle = i128::from(new.1) + i128::from(lim.idle);
                    assert!(i128::from(new.2) <= idle, "{lim:?} {old:?} {new:?}");
                    if let Some(a) = lim.absolute {
                        assert!(i128::from(new.2) <= i128::from(new.0) + i128::from(a));
                    }
                }
            }
            assert!(d.stored(1).is_some(), "the good row stays: {lim:?}");
        }
    }
}
