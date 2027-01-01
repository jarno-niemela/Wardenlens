//! #923 (ADR 0020 sections 2, 4 and 11), adversary round 1: long random runs of user changes against
//! a second model of the rules, two admins who remove each other from two processes, and the step
//! between the versions 9 and 10, cut off at every point of the write-ahead log.
#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::print_stdout,
    clippy::too_many_lines,
    reason = "tests: a failed setup step is a test failure"
)]

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use rusqlite::Connection;
use wardenlens_core::auth_store::NewUser;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionLimits, SessionRecord,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, UserId, Username};
use wardenlens_core::user_change::{
    Actor, LastAdmin, OwnPassword, PasswordOrigin, UserChange, UserChangeOutcome, UserRef,
};
use wardenlens_index::{Index, IndexError};

const T0: i64 = 1_700_000_000_000;
const HOST: Actor = Actor::CommandLine(LastAdmin::Keep);
const FORCE: Actor = Actor::CommandLine(LastAdmin::MayGo);
/// A hang guard only: no result depends on it.
const HANG: Duration = Duration::from_secs(120);

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn name(s: &str) -> Username {
    Username::parse(s).unwrap()
}

fn hash(n: u64) -> PasswordHash {
    PasswordHash::new(format!("$synthetic${n}").as_str()).unwrap()
}

fn dg(n: u64) -> SessionDigest {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&n.to_be_bytes());
    SessionDigest::from_bytes(bytes)
}

fn dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn record(user: UserId, digest: u64, now: i64) -> SessionRecord {
    let limits = SessionLimits::new(600, 0).unwrap();
    SessionRecord::start(dg(digest), user, at(now), &limits).unwrap()
}

fn new_user(n: &str, role: Role) -> NewUser {
    NewUser {
        name: name(n),
        role,
        password_hash: hash(0),
        password_origin: PasswordOrigin::Chosen,
        now: at(T0),
    }
}

fn sign_in(idx: &mut Index, user: UserId, digest: u64, now: i64) -> InsertOutcome {
    let known = idx.find_user(user).unwrap().unwrap().password_changed_at;
    let login = LoginInsert {
        session: record(user, digest, now),
        expected_password_changed_at: known,
        revoke: None,
    };
    idx.insert_session_for_login(&login, at(now)).unwrap()
}

// ---- a model of the rules ----

/// splitmix64: the same run every time.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Person {
    name: String,
    is_admin: bool,
    is_disabled: bool,
    hash: String,
    changed: i64,
    must: bool,
}

/// The users by id, and the end and the user of each session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Model {
    users: BTreeMap<i64, Person>,
    sessions: BTreeMap<u64, (i64, i64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Said {
    Changed,
    Same,
    NotFound,
    Refused,
    Own,
    Last,
}

impl Model {
    fn admins(&self) -> usize {
        let is_active = |p: &&Person| p.is_admin && !p.is_disabled;
        self.users.values().filter(is_active).count()
    }

    fn live(&self, session: u64, now: i64) -> Option<(i64, &Person)> {
        let (user, end) = self.sessions.get(&session)?;
        let person = self.users.get(user)?;
        (now < *end && !person.is_disabled).then_some((*user, person))
    }

    fn change(
        &mut self,
        session: Option<u64>,
        is_forced: bool,
        id: i64,
        change: &UserChange,
        now: i64,
    ) -> Said {
        let mut acting = None;
        if let Some(s) = session {
            match self.live(s, now) {
                Some((user, p)) if p.is_admin => acting = Some(user),
                _ => return Said::Refused,
            }
        }
        if !self.users.contains_key(&id) {
            return Said::NotFound;
        }
        if acting == Some(id) {
            return Said::Own;
        }
        let mut next = self.clone();
        let p = next.users.get_mut(&id).unwrap();
        match change {
            UserChange::Role(r) if (*r == Role::Admin) == p.is_admin => return Said::Same,
            UserChange::Role(r) => p.is_admin = *r == Role::Admin,
            UserChange::Enable if !p.is_disabled => return Said::Same,
            UserChange::Enable => p.is_disabled = false,
            UserChange::Disable => p.is_disabled = true,
            UserChange::Delete => {}
            UserChange::Password { hash, origin } => {
                hash.expose().clone_into(&mut p.hash);
                p.changed = now.max(p.changed + 1);
                p.must = *origin == PasswordOrigin::Generated;
            }
        }
        if matches!(change, UserChange::Delete) {
            next.users.remove(&id);
        }
        if !matches!(change, UserChange::Enable) {
            next.sessions.retain(|_, (user, _)| *user != id);
        }
        if self.admins() > 0 && next.admins() == 0 && (session.is_some() || !is_forced) {
            return Said::Last;
        }
        *self = next;
        Said::Changed
    }
}

fn stored(idx: &Index, raw: &Connection) -> Model {
    let users = idx.list_users().unwrap().into_iter().map(|u| {
        let person = Person {
            name: u.name.as_str().to_owned(),
            is_admin: u.role == Role::Admin,
            is_disabled: u.disabled,
            hash: u.password_hash.expose().to_owned(),
            changed: u.password_changed_at.as_i64(),
            must: u.must_change_password,
        };
        (u.id.get(), person)
    });
    let users = users.collect();
    let mut rows = raw
        .prepare("SELECT digest, user_id, expires_at_ms FROM sessions")
        .unwrap();
    let sessions = rows
        .query_map([], |r| {
            let digest: Vec<u8> = r.get(0)?;
            let n = u64::from_be_bytes(digest[..8].try_into().unwrap());
            Ok((n, (r.get(1)?, r.get(2)?)))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    Model { users, sessions }
}

fn said(done: Result<UserChangeOutcome, IndexError>) -> Said {
    match done {
        Ok(UserChangeOutcome::Changed) => Said::Changed,
        Ok(UserChangeOutcome::Same) => Said::Same,
        Ok(UserChangeOutcome::NotFound) => Said::NotFound,
        Err(IndexError::ActorRefused) => Said::Refused,
        Err(IndexError::OwnAccount) => Said::Own,
        Err(IndexError::LastAdmin) => Said::Last,
        Err(e) => panic!("{e:?}"),
    }
}

/// Logins, changes by sessions (also old ones), changes by the host, own passwords and new users in
/// any order, with a clock that also goes back. After each step the whole store equals the model.
#[test]
fn a_long_run_of_changes_always_leaves_the_store_as_the_rules_say() {
    let mut seen: BTreeMap<String, u32> = BTreeMap::new();
    for seed in 0..4u64 {
        let mut rng = Rng(seed);
        let dir = dir();
        let path = dir.path().join("index.db");
        let mut idx = Index::open(&path).unwrap();
        let raw = Connection::open(&path).unwrap();
        let mut model = Model::default();
        let (mut now, mut next_digest) = (T0, 1u64);
        for step in 0..400u64 {
            now += i64::try_from(rng.below(60_000)).unwrap() - 10_000;
            let ids: Vec<i64> = model.users.keys().copied().collect();
            // One id in eight or so is of nobody (any more).
            let id = ids
                .get(usize::try_from(rng.below(8)).unwrap() % (ids.len() + 1))
                .copied()
                .unwrap_or(9_999);
            let session = 1 + rng.below(next_digest);
            let session = if rng.below(2) == 0 {
                // One that exists, if there is one: else most would be over.
                let live: Vec<u64> = model.sessions.keys().copied().collect();
                let n = usize::try_from(rng.below(64)).unwrap();
                live.get(n % live.len().max(1)).copied().unwrap_or(session)
            } else {
                session
            };
            let label = match rng.below(10) {
                0 if model.users.len() < 5 => {
                    let n = format!("u{step}");
                    let is_admin = rng.below(2) == 0;
                    let role = if is_admin { Role::Admin } else { Role::Viewer };
                    let made = idx.add_user(&HOST, &new_user(&n, role)).unwrap().get();
                    assert!(model.users.keys().all(|old| *old < made), "ids only grow");
                    let person = Person {
                        name: n,
                        is_admin,
                        is_disabled: false,
                        hash: hash(0).expose().to_owned(),
                        changed: T0,
                        must: false,
                    };
                    model.users.insert(made, person);
                    "add".to_owned()
                }
                0..=3 => {
                    let Some(p) = model.users.get(&id) else {
                        continue;
                    };
                    let is_in = !p.is_disabled;
                    // No more than eight logins of a user, so that none is evicted here.
                    model.sessions.retain(|_, (_, end)| *end > now);
                    let n = model.sessions.values().filter(|(u, _)| *u == id).count();
                    idx.prune_expired_sessions(at(now)).unwrap();
                    if n >= 8 {
                        continue;
                    }
                    let user = UserId::new(id).unwrap();
                    let done = sign_in(&mut idx, user, next_digest, now);
                    assert_eq!(done == InsertOutcome::Inserted, is_in);
                    if is_in {
                        model.sessions.insert(next_digest, (id, now + 600_000));
                    }
                    next_digest += 1;
                    "login".to_owned()
                }
                4 => {
                    let Some(p) = model.users.get(&id) else {
                        continue;
                    };
                    let is_stale = rng.below(4) == 0;
                    let known = p.changed - i64::from(is_stale);
                    let new = OwnPassword {
                        hash: hash(step),
                        expected_password_changed_at: at(known),
                        session: record(UserId::new(id).unwrap(), next_digest, now),
                    };
                    let is_ok = !is_stale && model.live(session, now).is_some_and(|l| l.0 == id);
                    let done = idx
                        .change_own_password(&dg(session), &new, at(now))
                        .unwrap();
                    assert_eq!(done == InsertOutcome::Inserted, is_ok, "{seed}/{step}");
                    if is_ok {
                        let p = model.users.get_mut(&id).unwrap();
                        hash(step).expose().clone_into(&mut p.hash);
                        p.changed = now.max(p.changed + 1);
                        p.must = false;
                        model.sessions.retain(|_, (user, _)| *user != id);
                        model.sessions.insert(next_digest, (id, now + 600_000));
                    }
                    next_digest += 1;
                    format!("own {is_ok}")
                }
                _ => {
                    let change = match rng.below(8) {
                        0 | 1 => UserChange::Role(Role::Admin),
                        2 => UserChange::Role(Role::Viewer),
                        3 => UserChange::Disable,
                        4 => UserChange::Enable,
                        5 => UserChange::Delete,
                        6 => UserChange::Password {
                            hash: hash(step),
                            origin: PasswordOrigin::Generated,
                        },
                        _ => UserChange::Password {
                            hash: hash(step),
                            origin: PasswordOrigin::Chosen,
                        },
                    };
                    let (actor, by, is_forced) = match rng.below(8) {
                        0 | 1 => (HOST, None, false),
                        2 => (FORCE, None, true),
                        _ => (Actor::Session(dg(session)), Some(session), false),
                    };
                    let want = model.change(by, is_forced, id, &change, now);
                    let user = UserRef::Id(UserId::new(id).unwrap());
                    let got = said(idx.change_user(&actor, &user, &change, at(now)));
                    assert_eq!(got, want, "{seed}/{step}: {change:?} of {id} by {actor:?}");
                    format!("change {want:?} session={}", by.is_some())
                }
            };
            *seen.entry(label).or_default() += 1;
            assert_eq!(stored(&idx, &raw), model, "{seed}/{step}");
        }
    }
    // The run reaches every answer, or it would prove little.
    for label in [
        "add",
        "login",
        "own true",
        "own false",
        "change Changed session=true",
        "change Refused session=true",
        "change Own session=true",
        "change Same session=true",
        "change NotFound session=true",
        "change Changed session=false",
        "change Last session=false",
    ] {
        assert!(
            seen.get(label).is_some_and(|n| *n >= 3),
            "{label}: {seen:?}"
        );
    }
}

// ---- two at once ----

/// Set for a child process: `<path>|<own session>|<user to act on>|<change 0 to 2>`.
const CHILD: &str = "WARDENLENS_ADV923_CHILD";

/// Not a test of its own: the body of a child process of the test below (one process opens an index
/// only once). It opens the index, says so, waits for the word and makes its change.
#[test]
fn child_process_of_the_two_admins() {
    let Ok(job) = std::env::var(CHILD) else {
        return;
    };
    let parts: Vec<&str> = job.split('|').collect();
    let mut idx = Index::open(Path::new(parts[0])).unwrap();
    let actor = Actor::Session(dg(parts[1].parse().unwrap()));
    let user = UserRef::Id(UserId::new(parts[2].parse().unwrap()).unwrap());
    let change = match parts[3] {
        "0" => UserChange::Disable,
        "1" => UserChange::Delete,
        _ => UserChange::Role(Role::Viewer),
    };
    println!("\nready");
    std::io::stdin().read_line(&mut String::new()).unwrap();
    println!(
        "\n{:?}",
        said(idx.change_user(&actor, &user, &change, at(T0)))
    );
}

/// Two admins act on each other at the same moment from two processes. Whoever is second is logged
/// out by then: one admin stays, and is still logged in.
#[test]
fn two_admins_who_remove_each_other_at_once_leave_exactly_one_who_is_still_logged_in() {
    for round in 0..6 {
        let dir = dir();
        let path = dir.path().join("index.db");
        let mut idx = Index::open(&path).unwrap();
        let ann = idx.add_user(&HOST, &new_user("ann", Role::Admin)).unwrap();
        let ada = idx.add_user(&HOST, &new_user("ada", Role::Admin)).unwrap();
        sign_in(&mut idx, ann, 1, T0);
        sign_in(&mut idx, ada, 2, T0);
        let (tx, rx) = mpsc::channel();
        let mut inputs = Vec::new();
        let mut children = Vec::new();
        for (own, other) in [(1u64, ada), (2, ann)] {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "child_process_of_the_two_admins", "--nocapture"])
                .env(
                    CHILD,
                    format!("{}|{own}|{}|{}", path.display(), other.get(), round % 3),
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            inputs.push(child.stdin.take().unwrap());
            let out = BufReader::new(child.stdout.take().unwrap());
            children.push(child);
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in out.lines().map_while(Result::ok) {
                    if ["ready", "Changed", "Refused", "Last"].contains(&line.as_str()) {
                        let _ = tx.send((own, line));
                    }
                }
            });
        }
        for _ in 0..2 {
            assert_eq!(rx.recv_timeout(HANG).unwrap().1, "ready");
        }
        for input in &mut inputs {
            input.write_all(b"go\n").unwrap();
        }
        let mut said = [
            rx.recv_timeout(HANG).unwrap(),
            rx.recv_timeout(HANG).unwrap(),
        ];
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        said.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!([&said[0].1, &said[1].1], ["Changed", "Refused"], "{round}");
        let left = stored(&idx, &Connection::open(&path).unwrap());
        assert_eq!(left.admins(), 1);
        let logged_in: Vec<u64> = left.sessions.keys().copied().collect();
        assert_eq!(logged_in, [said[0].0], "round {round}");
    }
}

// ---- the own password ----

/// "ends every login of the user and starts a new one, so a copied cookie ends too": the cookie that
/// asked must not work afterwards, whatever the caller passes.
#[test]
fn the_session_that_changed_its_own_password_never_works_afterwards() {
    let dir = dir();
    let mut idx = Index::open(&dir.path().join("index.db")).unwrap();
    let vic = idx.add_user(&HOST, &new_user("vic", Role::Viewer)).unwrap();
    sign_in(&mut idx, vic, 1, T0);
    let new = OwnPassword {
        hash: hash(1),
        expected_password_changed_at: at(T0),
        session: record(vic, 1, T0 + 5),
    };
    let done = idx.change_own_password(&dg(1), &new, at(T0 + 5));
    assert!(
        !matches!(done, Ok(InsertOutcome::Inserted)),
        "the old session id lives on: {:?}",
        idx.find_session(&dg(1)).unwrap()
    );
}

// ---- versions 9 and 10 ----

fn version(path: &Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

/// The statements for the owner, read from the document itself.
fn back_to_9() -> String {
    let doc = include_str!("../../../docs/deploy.md");
    let from = doc.split_once("**From 10 to 9.**").unwrap().1;
    let block = from.split_once("<<'SQL'\n").unwrap().1;
    block.split_once("\nSQL\n").unwrap().0.to_owned()
}

fn some_users(path: &Path) -> (Index, Model) {
    let mut idx = Index::open(path).unwrap();
    for (n, role) in [
        ("ann", Role::Admin),
        ("vic", Role::Viewer),
        ("ada", Role::Admin),
    ] {
        let id = idx.add_user(&HOST, &new_user(n, role)).unwrap();
        sign_in(&mut idx, id, u64::try_from(id.get()).unwrap(), T0);
    }
    let gone = idx.add_user(&HOST, &new_user("gone", Role::Admin)).unwrap();
    idx.change_user(&HOST, &UserRef::Id(gone), &UserChange::Delete, at(T0))
        .unwrap();
    let model = stored(&idx, &Connection::open(path).unwrap());
    (idx, model)
}

/// Back and forward again, three times: nothing but the mark is lost, and the id of a deleted user
/// is never given to another one.
#[test]
fn going_back_to_9_and_forward_again_keeps_users_logins_and_the_ids_that_are_used_up() {
    let dir = dir();
    let path = dir.path().join("index.db");
    let (mut idx, before) = some_users(&path);
    let vic = UserRef::Name(name("vic"));
    for round in 0..3 {
        let generated = UserChange::Password {
            hash: hash(0),
            origin: PasswordOrigin::Generated,
        };
        idx.change_user(&HOST, &vic, &generated, at(T0)).unwrap();
        let marked = stored(&idx, &Connection::open(&path).unwrap());
        drop(idx);
        let raw = Connection::open(&path).unwrap();
        raw.execute_batch(&back_to_9()).unwrap();
        drop(raw);
        assert_eq!(version(&path), 9);
        idx = Index::open(&path).unwrap();
        assert_eq!(version(&path), 11);
        let mut want = marked;
        for p in want.users.values_mut() {
            assert_eq!(p.must, p.name == "vic", "round {round}");
            p.must = false;
        }
        assert_eq!(stored(&idx, &Connection::open(&path).unwrap()), want);
    }
    let made = idx
        .add_user(&HOST, &new_user("next", Role::Viewer))
        .unwrap();
    assert_eq!(made.get(), 5, "4 was the id of the deleted user");
    assert_eq!(before.users.len(), 3);
}

fn copy_cut(path: &Path, to: &Path, wal_len: usize) -> PathBuf {
    let db = to.join("index.db");
    std::fs::copy(path, &db).unwrap();
    let wal = std::fs::read(path.with_file_name("index.db-wal")).unwrap();
    std::fs::write(to.join("index.db-wal"), &wal[..wal_len]).unwrap();
    for f in ["index.db", "index.db-wal"] {
        std::fs::set_permissions(to.join(f), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    db
}

/// The step from 9 to 10 is cut off after every page it writes, and in the middle of each, as a power
/// cut would. The next start always finishes it, with every user and login as before.
#[test]
fn a_step_to_10_that_is_cut_off_anywhere_is_finished_by_the_next_start() {
    let first = dir();
    let path = first.path().join("index.db");
    let (idx, want) = some_users(&path);
    drop(idx);
    // This connection stays open, so that the log of the step is not written back and removed.
    let keep = Connection::open(&path).unwrap();
    keep.execute_batch(&back_to_9()).unwrap();
    keep.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    drop(Index::open(&path).unwrap());
    let len = usize::try_from(
        std::fs::metadata(path.with_file_name("index.db-wal"))
            .unwrap()
            .len(),
    )
    .unwrap();
    let page: usize = keep
        .query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))
        .map(|n| usize::try_from(n).unwrap())
        .unwrap();
    let frame = page + 24;
    assert!(len > 32 + frame, "the step was written to the log: {len}");
    let mut cuts = vec![0, 17, 32];
    let mut end = 32;
    while end < len {
        cuts.extend([end + 24, end + frame / 2, end + frame]);
        end += frame;
    }
    let mut old = 0;
    let mut new = 0;
    for cut in cuts.into_iter().filter(|c| *c <= len) {
        let dir = dir();
        let probe = tempfile::tempdir().unwrap();
        match version(&copy_cut(&path, probe.path(), cut)) {
            9 => old += 1,
            10 | 11 => new += 1,
            v => panic!("version {v} at {cut}"),
        }
        let db = copy_cut(&path, dir.path(), cut);
        let mut idx = Index::open(&db).unwrap_or_else(|e| panic!("cut at {cut} of {len}: {e:?}"));
        let raw = Connection::open(&db).unwrap();
        assert_eq!(stored(&idx, &raw), want, "cut at {cut} of {len}");
        assert_eq!(version(&db), 11);
        let ann = UserRef::Name(name("ann"));
        idx.change_user(&HOST, &ann, &UserChange::Disable, at(T0))
            .unwrap();
    }
    assert!(old > 3 && new > 0, "{old} before and {new} after the step");
}

// ---- what is shown ----

#[test]
fn no_type_of_a_change_shows_a_hash_or_a_digest() {
    let secret = PasswordHash::new("$synthetic$hunter2").unwrap();
    let mut user = new_user("vic", Role::Viewer);
    user.password_hash = secret.clone();
    let own = OwnPassword {
        hash: secret.clone(),
        expected_password_changed_at: at(T0),
        session: record(UserId::new(1).unwrap(), 0xABAB_ABAB_ABAB_ABAB, T0),
    };
    let change = UserChange::Password {
        hash: secret,
        origin: PasswordOrigin::Generated,
    };
    for shown in [
        format!("{user:?}"),
        format!("{own:?}"),
        format!("{change:?}"),
        format!("{:?}", Actor::Session(dg(0xABAB_ABAB_ABAB_ABAB))),
    ] {
        assert!(shown.contains("redacted"), "{shown}");
        for part in ["hunter2", "synthetic", "171", "abab"] {
            assert!(!shown.to_lowercase().contains(part), "{shown}");
        }
    }
}
