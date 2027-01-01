//! The state a test's pages talk to (ADR 0011 section 4): in-memory fakes of the core ports, seeded per
//! test through a builder, and a fake clock that moves only when the test says so. Nothing here is shared
//! between tests: every [`World`] is its own. Users and cameras are synthetic.

use std::collections::BTreeMap;
use std::future::Future;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use wardenlens_core::auth_store::{AuthStoreError, ChangeOutcome, SessionStore, UserStore};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, DisplayName, Host, LinkStatus,
    ModelRef, RtspPath, StreamSet,
};
use wardenlens_core::events::{EventSource, Verdict};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::remote::{MemoryRemoteStatus, RemoteState};
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionRecord, SessionUse,
};
use wardenlens_core::storage::{
    SegmentCursor, SegmentListError, SegmentLister, SegmentPage, StorageSnapshot, StorageStatus,
    StorageStatusError, Tier,
};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};

use crate::error::Error;
use crate::events::{EventQuery, EventSeed, FakeEvents};
use crate::layers::IcePorts;
use crate::masks::{FakeMasks, SeededMask};
use crate::recordings::{ClipRequest, Recordings, RequestLog, Run, SharedFiles};

mod users;

/// The fake clock's start: **2026-01-15T12:00:00Z** (ADR 0011 section 4), as Unix milliseconds.
pub const START_UNIX_MS: i64 = 1_768_478_400_000;

/// The documented password of the synthetic user, a credential for nothing (one trailing line ending of
/// the committed file removed, nothing else trimmed).
const PASSWORD_FILE: &str = include_str!("../../wardenlens-api/fixtures/synthetic-user.password");
/// The committed PHC string of that password at `Cost::CURRENT`.
const PHC_FILE: &str = include_str!("../../wardenlens-api/fixtures/synthetic-user.phc");

/// Removes exactly one trailing line ending (`\n` or `\r\n`); nothing else is trimmed.
pub(crate) fn one_line_ending_removed(text: &str) -> &str {
    text.strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text)
}

/// The password every seeded user has: the synthetic one. The login goes through the real
/// `wardenlens-api` verify against [`phc`].
#[must_use]
pub fn password() -> &'static str {
    one_line_ending_removed(PASSWORD_FILE)
}

/// The committed PHC string of [`password`].
#[must_use]
pub fn phc() -> &'static str {
    one_line_ending_removed(PHC_FILE)
}

/// The fake clock: a fixed instant that moves only through [`World::advance`].
#[derive(Debug)]
struct FakeClock(AtomicI64);

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Default)]
struct Db {
    users: Vec<UserRecord>,
    sessions: Vec<SessionRecord>,
    cameras: Vec<Camera>,
    /// The connection status of a camera, where a test seeded one ([`World::with_link`]); none means "not supervised".
    links: Vec<(CameraId, LinkStatus)>,
    /// What the storage route answers, where a test seeded it ([`World::with_storage`]); none is the state before the first
    /// check.
    storage: Option<StorageSnapshot>,
}

/// One test's backend state: the users, sessions and cameras (in memory), the fake clock and the
/// registered ICE ports. Cheap to clone; every clone is the same world (the router takes one clone for
/// each port it needs).
#[derive(Clone)]
pub struct World {
    db: Arc<Mutex<Db>>,
    clock: Arc<FakeClock>,
    ice: IcePorts,
    recordings: Recordings,
    events: FakeEvents,
    masks: FakeMasks,
    requests: RequestLog,
    /// Paths the server answers `401` whatever the session (a test-only switch, [`World::answer_401_on`]).
    denied: Arc<Mutex<Vec<String>>>,
    /// Paths whose next request the server answers `401`, once each ([`World::answer_401_once_on`]).
    denied_once: Arc<Mutex<Vec<String>>>,
    /// Paths the server answers `503` whatever the session ([`World::answer_503_on`]).
    unavailable: Arc<Mutex<Vec<String>>>,
    /// Paths whose next request the server answers `403 csrf_failed`, once each ([`World::answer_csrf_failed_once_on`]).
    csrf_failed: Arc<Mutex<Vec<String>>>,
    /// Whether the event socket's session re-validation fails ([`World::fail_session_revalidation`]).
    revalidation_fails: Arc<AtomicBool>,
    /// Whether the server answers with the rotated CSRF key ([`World::rotate_csrf_key`]).
    csrf_rotated: Arc<AtomicBool>,
    /// Whether the live capabilities route describes every connection as HTTP/2 ([`World::describe_connections_as_h2`]).
    h2_described: Arc<AtomicBool>,
    /// The clip and recap limits the router's clip routes and the capabilities document use ([`World::with_clip_limits`]).
    clip_limits: ClipLimits,
    /// The remote-access state of the health route ([`World::with_remote`]).
    remote: MemoryRemoteStatus,
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("World").finish_non_exhaustive()
    }
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

fn lock(db: &Mutex<Db>) -> MutexGuard<'_, Db> {
    db.lock().unwrap_or_else(PoisonError::into_inner)
}

fn lock_list(list: &Mutex<Vec<String>>) -> MutexGuard<'_, Vec<String>> {
    list.lock().unwrap_or_else(PoisonError::into_inner)
}

fn invalid(what: &str, why: impl std::fmt::Display) -> Error {
    Error::World(format!("{what}: {why}"))
}

impl World {
    /// An empty world at 2026-01-15T12:00:00Z with no users, no cameras and no registered ICE port.
    #[must_use]
    pub fn new() -> Self {
        Self {
            db: Arc::new(Mutex::new(Db::default())),
            clock: Arc::new(FakeClock(AtomicI64::new(START_UNIX_MS))),
            ice: IcePorts::new(),
            recordings: Recordings::new(),
            events: FakeEvents::new(),
            masks: FakeMasks::new(Timestamp::from_unix_millis(START_UNIX_MS)),
            requests: RequestLog::default(),
            denied: Arc::default(),
            denied_once: Arc::default(),
            unavailable: Arc::default(),
            csrf_failed: Arc::default(),
            revalidation_fails: Arc::default(),
            csrf_rotated: Arc::default(),
            h2_described: Arc::default(),
            clip_limits: ClipLimits::default(),
            remote: MemoryRemoteStatus::default(),
        }
    }

    /// Seeds a user with the synthetic password. Ids are 1, 2, ... in the order of seeding.
    ///
    /// # Errors
    ///
    /// [`Error::World`] when `name` is not a valid login name or the user already exists.
    pub fn with_user(self, name: &str, role: Role) -> Result<Self, Error> {
        let username = Username::parse(name).map_err(|e| invalid("a user name", e))?;
        let hash = PasswordHash::new(phc()).map_err(|e| invalid("the synthetic PHC string", e))?;
        let now = UnixMs::new(START_UNIX_MS).map_err(|e| invalid("the start instant", e))?;
        {
            let mut db = lock(&self.db);
            if db
                .users
                .iter()
                .any(|u| u.name.as_str() == username.as_str())
            {
                return Err(Error::World(format!("the user {name:?} is seeded twice")));
            }
            let next = i64::try_from(db.users.len())
                .unwrap_or(i64::MAX)
                .saturating_add(1);
            let id = UserId::new(next).ok_or_else(|| invalid("a user id", "out of range"))?;
            db.users.push(UserRecord {
                id,
                name: username,
                role,
                password_hash: hash,
                disabled: false,
                created_at: now,
                password_changed_at: now,
                must_change_password: false,
                preferences: UiPreferences::default(),
            });
        }
        Ok(self)
    }

    /// Seeds a synthetic camera (documentation address, a made-up model, one main stream).
    ///
    /// # Errors
    ///
    /// [`Error::World`] when `id` or `name` is not valid for a camera, or the id is already seeded.
    pub fn with_camera(self, id: &str, name: &str) -> Result<Self, Error> {
        self.seed_camera(id, name, false)
    }

    /// [`World::with_camera`] with a sub stream as well, so a client that asks for `stream=sub` finds it.
    ///
    /// # Errors
    ///
    /// See [`World::with_camera`].
    pub fn with_camera_and_sub(self, id: &str, name: &str) -> Result<Self, Error> {
        self.seed_camera(id, name, true)
    }

    fn seed_camera(self, id: &str, name: &str, sub: bool) -> Result<Self, Error> {
        let camera_id = CameraId::new(id).map_err(|e| invalid("a camera id", e))?;
        let camera = Camera::new(
            camera_id,
            DisplayName::new(name).map_err(|e| invalid("a camera name", e))?,
            ModelRef::new("acme", "synthetic-1").map_err(|e| invalid("the model", e))?,
            Host::new("192.0.2.10").map_err(|e| invalid("the host", e))?,
            NonZeroU16::MIN.saturating_add(553),
            StreamSet::new(
                RtspPath::new("/main").map_err(|e| invalid("the stream path", e))?,
                if sub {
                    Some(RtspPath::new("/sub").map_err(|e| invalid("the stream path", e))?)
                } else {
                    None
                },
            ),
        );
        {
            let mut db = lock(&self.db);
            if db.cameras.iter().any(|c| c.id() == camera.id()) {
                return Err(Error::World(format!("the camera {id:?} is seeded twice")));
            }
            db.cameras.push(camera);
        }
        Ok(self)
    }

    /// Gives the seeded camera `camera` a connection status, which the camera routes serve as its `connection`
    /// (a camera without one is not supervised, which the page shows as idle). A second call for the same camera replaces
    /// the first.
    ///
    /// # Errors
    ///
    /// [`Error::World`] when `camera` is not a valid id or is not a seeded camera.
    pub fn with_link(self, camera: &str, status: LinkStatus) -> Result<Self, Error> {
        let id = CameraId::new(camera).map_err(|e| invalid("the camera id", e))?;
        {
            let mut db = lock(&self.db);
            if !db.cameras.iter().any(|c| *c.id() == id) {
                return Err(invalid(
                    "a connection status",
                    format!("camera {camera} is not seeded"),
                ));
            }
            db.links.retain(|(c, _)| *c != id);
            db.links.push((id, status));
        }
        Ok(self)
    }

    /// Records an ONVIF event source for the seeded camera `camera`, as `serve` does for a model whose event driver it has
    /// (a camera without one reports `event_source: "none"`). It changes what the camera routes say and delivers no event.
    ///
    /// # Errors
    ///
    /// [`Error::World`] when `camera` is not a seeded camera.
    pub fn with_event_source(self, camera: &str) -> Result<Self, Error> {
        {
            let mut db = lock(&self.db);
            let seeded = db
                .cameras
                .iter_mut()
                .find(|c| c.id().as_str() == camera)
                .ok_or_else(|| {
                    invalid("an event source", format!("camera {camera} is not seeded"))
                })?;
            *seeded = seeded.clone().with_event_source(Some(EventSource::Onvif));
        }
        Ok(self)
    }

    /// Makes the storage route answer `snapshot` (without this: the state before the first check, nothing measured).
    #[must_use]
    pub fn with_storage(self, snapshot: StorageSnapshot) -> Self {
        lock(&self.db).storage = Some(snapshot);
        self
    }

    /// Makes the health route report the remote-access state `state` (without this: unknown).
    #[must_use]
    pub fn with_remote(self, state: RemoteState) -> Self {
        self.remote.set(state);
        self
    }

    /// The remote-access state, for the router.
    pub(crate) fn remote_status(&self) -> MemoryRemoteStatus {
        self.remote.clone()
    }

    /// Seeds recordings of the camera `camera` (which must be seeded too): each [`Run`] is a stretch of back-to-back
    /// segments of the synthetic fixture, relative to the start of the world. The recordings listing and the clip route
    /// of the router serve them.
    ///
    /// # Errors
    ///
    /// [`Error::World`] when `camera` is not a valid id, is not a seeded camera, or a run does not fit the recorder's time range.
    pub fn with_recordings(self, camera: &str, runs: &[Run]) -> Result<Self, Error> {
        let id = CameraId::new(camera).map_err(|e| invalid("the camera id", e))?;
        if !lock(&self.db).cameras.iter().any(|c| *c.id() == id) {
            return Err(invalid(
                "recordings",
                format!("camera {camera} is not seeded"),
            ));
        }
        for run in runs {
            self.recordings.add_run(&id, START_UNIX_MS, *run)?;
        }
        Ok(self)
    }

    /// Sets the clip and recap limits the server runs with (default: [`ClipLimits::default`], ADR 0008 section 10's values), so
    /// a test can run the recap window the operator configured (`recap.window_secs`, #724). The clip routes enforce them and
    /// the live capabilities document reports them. Call it before the fixture starts: the router is built from the world then.
    #[must_use]
    pub const fn with_clip_limits(mut self, limits: ClipLimits) -> Self {
        self.clip_limits = limits;
        self
    }

    /// The limits of [`World::with_clip_limits`].
    pub(crate) const fn clip_limits(&self) -> ClipLimits {
        self.clip_limits
    }

    /// Turns the events routes on: the router serves the events list and the event socket over this world's events (none
    /// yet), which a test fills with [`World::with_event`] before the page loads and [`World::open_event`] and
    /// [`World::close_event`] while it is on screen. A world that never calls this (or `with_event`) answers `503` on both,
    /// as the router does without an event service.
    #[must_use]
    pub fn with_events(self) -> Self {
        self.events.enable();
        self
    }

    /// Seeds one event of history (no message is pushed) and turns the events routes on.
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the id, camera or kind is not valid, a time is out of range, or the id is already seeded.
    pub fn with_event(self, seed: &EventSeed<'_>) -> Result<Self, Error> {
        self.with_judged_event(seed, Verdict::None)
    }

    /// [`World::with_event`] with a verdict (task #823); only a `motion` event takes one other than `None`.
    ///
    /// # Errors
    ///
    /// [`Error::World`] as for [`World::with_event`], and when the kind takes no verdict.
    pub fn with_judged_event(self, seed: &EventSeed<'_>, verdict: Verdict) -> Result<Self, Error> {
        self.events.store(seed, verdict)?;
        Ok(self.with_events())
    }

    /// Opens an event now: it is stored and an `opened` message goes to every event socket. Returns the message's `seq`.
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the seed has an end, is not valid, or its id exists.
    pub fn open_event(&self, seed: &EventSeed<'_>) -> Result<u64, Error> {
        self.open_judged_event(seed, Verdict::None)
    }

    /// [`World::open_event`] with a verdict (task #823), such as `Pending` for one that is being judged.
    ///
    /// # Errors
    ///
    /// [`Error::World`] as for [`World::open_event`], and when the kind takes no verdict.
    pub fn open_judged_event(&self, seed: &EventSeed<'_>, verdict: Verdict) -> Result<u64, Error> {
        self.events.open(seed, verdict)
    }

    /// Changes the verdict on an event, open or closed: it is stored and an `updated` message goes to every event socket. Returns
    /// the message's `seq`.
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the event is unknown or the change is not one the service makes (`Verdict::may_become`).
    pub fn judge_event(&self, id: u64, verdict: Verdict) -> Result<u64, Error> {
        self.events.judge(id, verdict)
    }

    /// From now on a "Not a false alarm" of a user is stored and answered, but no socket hears of it.
    pub fn silence_corrections(&self) {
        self.events.silence_corrections();
    }

    /// Lets every "Not a false alarm" of a user wait before it is stored, or lets those that wait go on.
    pub fn hold_corrections(&self, hold: bool) {
        self.events.hold_corrections(hold);
    }

    /// Takes an event out of the store without a message, as the retention of the filtered events does.
    pub fn delete_event(&self, id: u64) {
        self.events.delete(id);
    }

    /// Closes an open event at `at_ms`: it is stored closed and a `closed` message goes to every event socket. Returns the
    /// message's `seq`.
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the event is unknown or closed already, or `at_ms` is out of range.
    pub fn close_event(&self, id: u64, at_ms: i64) -> Result<u64, Error> {
        self.events.close(id, at_ms)
    }

    /// Closes every event socket with `1001` (a service shutdown, ADR 0007 section 9), and, the signal being sticky, any socket
    /// opened after it: a page that reconnects keeps being closed. The close code the page sees is the real server's.
    pub fn stop_event_sockets(&self) {
        self.events.stop_sockets();
    }

    /// The requests to the events list so far, in order: what filter and cursor the page asked for.
    #[must_use]
    pub fn event_queries(&self) -> Vec<EventQuery> {
        self.requests
            .all()
            .iter()
            .filter_map(|r| EventQuery::parse(r))
            .collect()
    }

    /// Gives a seeded camera a false-alarm filter that is on and has learned nothing yet (task #912).
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the camera is not seeded.
    pub fn with_mask(self, camera: &str) -> Result<Self, Error> {
        let id = CameraId::new(camera).map_err(|e| invalid("the camera id", e))?;
        if !lock(&self.db).cameras.iter().any(|c| *c.id() == id) {
            return Err(invalid("a mask", format!("camera {camera} is not seeded")));
        }
        self.masks.seed(&id);
        Ok(self)
    }

    /// Changes the filter of `camera` behind the back of the page.
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the camera has none ([`World::with_mask`]).
    pub fn change_mask(
        &self,
        camera: &str,
        change: impl FnOnce(&mut SeededMask),
    ) -> Result<(), Error> {
        if self.masks.change(camera, change) {
            Ok(())
        } else {
            Err(invalid("a mask", format!("camera {camera} has none")))
        }
    }

    /// The masks, for the router, when the world serves them.
    pub(crate) fn masks_port(&self) -> Option<FakeMasks> {
        self.masks.is_enabled().then(|| self.masks.clone())
    }

    /// The events, for the router, when the world serves them.
    pub(crate) fn events_port(&self) -> Option<FakeEvents> {
        self.events.enabled().then(|| self.events.clone())
    }

    /// Seeds recordings of `camera` on the **archive** tier: as [`World::with_recordings`], but the rows say `archive` and the
    /// files are on the archive volume, so the listing reports the tier and [`World::set_archive_available`] decides whether
    /// their clips can be served (task #310).
    ///
    /// # Errors
    ///
    /// [`Error::World`] as for [`World::with_recordings`].
    pub fn with_archive_recordings(self, camera: &str, runs: &[Run]) -> Result<Self, Error> {
        let id = CameraId::new(camera).map_err(|e| invalid("the camera id", e))?;
        if !lock(&self.db).cameras.iter().any(|c| *c.id() == id) {
            return Err(invalid(
                "archive recordings",
                format!("camera {camera} is not seeded"),
            ));
        }
        for run in runs {
            self.recordings
                .add_run_on(&id, START_UNIX_MS, *run, Tier::Archive)?;
        }
        Ok(self)
    }

    /// Makes the archive volume answer (`true`, the default) or not (`false`): while it does not, a clip that reaches an
    /// archive-tier segment is the real route's `503` with no `Retry-After`. It can be flipped at any time, and takes effect
    /// for the next request.
    pub fn set_archive_available(&self, available: bool) {
        self.recordings.set_archive_available(available);
    }

    /// Every request the server has seen, as `path?query`, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<String> {
        self.requests.all()
    }

    /// Every request the server has seen as `(path?query, carried an X-Wardenlens-Csrf header)`, in order. Only the
    /// presence is kept, never the value (#666).
    #[must_use]
    pub fn requests_with_csrf(&self) -> Vec<(String, bool)> {
        self.requests.all_with_csrf()
    }

    /// Resolves once the server has seen `n` requests whose `path?query` starts with `prefix` (an event-driven wait, no sleep;
    /// wrap it in a hang guard). The event socket's upgrades are logged too, so a test counts the page's reconnects with it.
    pub async fn wait_for_requests(&self, prefix: &str, n: usize) {
        self.requests.wait_for_count(prefix, n).await;
    }

    /// Like `wait_for_requests`, but counts only requests whose path (before any `?`) is exactly `path`, so a sibling route
    /// that shares the prefix (`/api/v1/cameras/{id}/live` for `/api/v1/cameras`) does not meet the wait.
    pub async fn wait_for_path_requests(&self, path: &str, n: usize) {
        self.requests.wait_for_path_count(path, n).await;
    }

    /// The requests to the clip route so far, in order: what range the page asked for and whether it asked for a
    /// download.
    #[must_use]
    pub fn clip_requests(&self) -> Vec<ClipRequest> {
        self.requests
            .all()
            .iter()
            .filter_map(|r| ClipRequest::parse(r))
            .collect()
    }

    /// The request log the server writes to.
    pub(crate) fn request_log(&self) -> RequestLog {
        self.requests.clone()
    }

    /// The segment files of the recordings, for the router.
    pub(crate) fn segment_files(&self) -> SharedFiles {
        self.recordings.files()
    }

    /// Moves the fake clock forward. The only thing that moves it. This moves the **server's** clock only: a
    /// test that wants the page's clock to follow calls [`Fixture::advance`](crate::Fixture::advance),
    /// which does both.
    pub fn advance(&self, by: Duration) {
        let ms = i64::try_from(by.as_millis()).unwrap_or(i64::MAX);
        // A saturating add through the atomic: a `Duration` that does not fit pins the clock at the end
        // of time rather than wrapping it into the past.
        let _previous = self
            .clock
            .0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |now| {
                Some(now.saturating_add(ms))
            });
    }

    /// The fake clock's instant.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// The clock as the router takes it.
    pub(crate) fn clock(&self) -> Arc<dyn Clock + Send + Sync> {
        self.clock.clone()
    }

    /// Registers the port of a listener the harness owns as an ICE (STUN or TURN) port the WebRTC wrapper
    /// allows. **Empty by default**: the NVR's own port, or any other local service's, is refused.
    /// Register before the browser is launched (`Fixture::start` takes the list from the world): the
    /// wrapper of a target is built when the target is attached.
    pub fn allow_ice_port(&self, port: u16) {
        self.ice.allow(port);
    }

    /// The registered ICE ports, for the [`Layers`](crate::Layers) of the browser that is launched for this
    /// world: the wrapper of its adopted page is built from them at launch.
    #[must_use]
    pub fn ice_ports(&self) -> IcePorts {
        self.ice.clone()
    }

    /// The number of sessions in the fake session store.
    #[must_use]
    pub fn session_count(&self) -> usize {
        lock(&self.db).sessions.len()
    }

    /// Ends every session in the fake store, as an expired or revoked session would be: the next call that carries the
    /// browser's cookie is answered `401`. Returns how many sessions were ended.
    pub fn end_sessions(&self) -> usize {
        let mut db = lock(&self.db);
        let n = db.sessions.len();
        db.sessions.clear();
        n
    }

    /// Another admin has given the user another role. The sessions stay as they are.
    ///
    /// # Errors
    ///
    /// [`Error::World`] if there is no such user.
    pub fn set_role(&self, name: &str, role: Role) -> Result<(), Error> {
        let mut db = lock(&self.db);
        let user = db.users.iter_mut().find(|u| u.name.as_str() == name);
        let user = user.ok_or_else(|| Error::World(format!("there is no user {name:?}")))?;
        user.role = role;
        Ok(())
    }

    /// From now on the server answers `401` to every request for exactly `path` (no query, no prefix), whatever the
    /// session, so a test can end one call of a page and leave the others alone (#640). The session stays valid.
    pub fn answer_401_on(&self, path: &str) {
        lock_list(&self.denied).push(path.to_owned());
    }

    /// The next request for exactly `path` is answered `401`, whatever the session, and the one after it as usual: what a
    /// request gets that was sent with the cookie of an older session, just before a login in another tab (#879).
    pub fn answer_401_once_on(&self, path: &str) {
        lock_list(&self.denied_once).push(path.to_owned());
    }

    /// Whether the request for `path` is answered `401` ([`World::answer_401_on`], or [`World::answer_401_once_on`],
    /// which this uses up).
    pub(crate) fn answers_401(&self, path: &str) -> bool {
        let mut once = lock_list(&self.denied_once);
        if let Some(at) = once.iter().position(|p| p == path) {
            once.remove(at);
            return true;
        }
        lock_list(&self.denied).iter().any(|p| p == path)
    }

    /// Marks a user: the password was generated and must be changed (ADR 0020 section 4). `false`: no such user.
    pub fn must_change_password(&self, name: &str) -> bool {
        let mut db = lock(&self.db);
        let user = db.users.iter_mut().find(|u| u.name.as_str() == name);
        user.map(|u| u.must_change_password = true).is_some()
    }

    /// The users as the store has them: name, role, whether disabled, whether the password must be changed (#880).
    #[must_use]
    pub fn users(&self) -> Vec<(String, Role, bool, bool)> {
        let db = lock(&self.db);
        let user = |u: &UserRecord| {
            let name = u.name.as_str().to_owned();
            (name, u.role, u.disabled, u.must_change_password)
        };
        db.users.iter().map(user).collect()
    }

    /// Disables a user or takes that back, as the command line does. `false`: no such user.
    pub fn set_disabled(&self, name: &str, disabled: bool) -> bool {
        let mut db = lock(&self.db);
        let user = db.users.iter_mut().find(|u| u.name.as_str() == name);
        user.map(|u| u.disabled = disabled).is_some()
    }

    /// From now on the server answers `503` to every request for exactly `path` (no query, no prefix), as a server whose
    /// settings for that route are missing does, so a test can make one call of a page fail and leave the others alone
    /// (#570: the live capabilities, whose failure the player answers by detecting). The session stays valid.
    pub fn answer_503_on(&self, path: &str) {
        lock_list(&self.unavailable).push(path.to_owned());
    }

    /// Undoes [`World::answer_503_on`] for `path`: from the next request on the route answers as usual (#717: a server that
    /// recovers). A path never set is left alone.
    pub fn stop_answering_503_on(&self, path: &str) {
        lock_list(&self.unavailable).retain(|p| p != path);
    }

    /// Whether [`World::answer_503_on`] was set for `path`.
    pub(crate) fn answers_503(&self, path: &str) -> bool {
        lock_list(&self.unavailable).iter().any(|p| p == path)
    }

    /// The next request for exactly `path` (no query, no prefix) is answered `403 csrf_failed`, as when the CSRF key was
    /// rotated; the one after it is answered as usual (#542). Calling it twice for a path arms two answers.
    pub fn answer_csrf_failed_once_on(&self, path: &str) {
        lock_list(&self.csrf_failed).push(path.to_owned());
    }

    /// Rotates the server's CSRF key for real, as `wardenlens auth rotate-csrf-key` does (#672): from the next request on the
    /// real check of the real router is made under another key, so the token a page holds is refused `403 csrf_failed` on a
    /// media `GET` and the session bootstrap hands out the new key's token. The session cookie stays valid. Once rotated, the
    /// first key never comes back (the call is idempotent).
    pub fn rotate_csrf_key(&self) {
        self.csrf_rotated.store(true, Ordering::SeqCst);
    }

    /// From now on the live capabilities route (`GET /api/v1/live/capabilities`, #570) is answered as if the connection were
    /// HTTP/2: the harness listens on plain HTTP/1.1, so without this the real handler says `http/1.1` and recommends
    /// `ws` to every client. It changes the one fact the handler reads from the request (its HTTP version) on that one
    /// route and nothing else, so the real handler still classes the client and builds the document. A browser test that
    /// makes the page believe it is on h2 (`pretend_http2`) calls this too, so the server and the page agree.
    pub fn describe_connections_as_h2(&self) {
        self.h2_described.store(true, Ordering::SeqCst);
    }

    /// Whether [`World::describe_connections_as_h2`] was called.
    pub(crate) fn describes_h2(&self) -> bool {
        self.h2_described.load(Ordering::SeqCst)
    }

    /// Whether [`World::rotate_csrf_key`] was called.
    pub(crate) fn csrf_rotated(&self) -> bool {
        self.csrf_rotated.load(Ordering::SeqCst)
    }

    /// Consumes one armed [`World::answer_csrf_failed_once_on`] answer for `path`: `true` once per arming.
    pub(crate) fn take_csrf_failed(&self, path: &str) -> bool {
        let mut armed = lock_list(&self.csrf_failed);
        match armed.iter().position(|p| p == path) {
            Some(at) => {
                armed.remove(at);
                true
            }
            None => false,
        }
    }

    /// While `on`, the 30 s session re-validation of every long-lived response fails as a store error (the server's own
    /// lookup of a session that has already authenticated, `SessionStore::find_authenticated`). One `AuthRevalidator` is
    /// shared, so this covers HTTP live streams as well as the event socket; every request's own lookup is untouched. The third
    /// failed period in a row closes each open socket `1011` (ADR 0007 section 9; W2 failing store, form A). The server's timer is tokio's, not the fake
    /// clock's, and starts at the upgrade's own session lookup (the reference point): the first tick is 30 s after it, so if
    /// the switch is on before that first tick the `1011` comes 90 to 95 s after that lookup. A switch that goes on later moves
    /// the `1011` a period later. #631.
    pub fn fail_session_revalidation(&self, on: bool) {
        self.revalidation_fails.store(on, Ordering::SeqCst);
    }

    /// The number of seeded users.
    #[must_use]
    pub fn user_count(&self) -> usize {
        lock(&self.db).users.len()
    }
}

// ---- the ports ----

impl TokenStore for World {
    /// No bearer token exists in a browser test: the pages use the session cookie.
    fn find(
        &self,
        _id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        std::future::ready(Ok(None))
    }
}

impl CameraDirectory for World {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(lock(&self.db).cameras.clone()))
    }

    fn get(
        &self,
        id: &CameraId,
    ) -> impl Future<Output = Result<Option<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(lock(&self.db)
            .cameras
            .iter()
            .find(|c| c.id() == id)
            .cloned()))
    }
}

impl CameraStatus for World {
    fn status(&self, id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(
            lock(&self.db)
                .links
                .iter()
                .find(|(c, _)| c == id)
                .map(|(_, s)| *s),
        )
    }
}

impl StorageStatus for World {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        std::future::ready(Ok(lock(&self.db)
            .storage
            .unwrap_or_else(StorageSnapshot::initial)))
    }
}

impl SegmentLister for World {
    fn list(
        &self,
        camera: &CameraId,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cursor: Option<&SegmentCursor>,
    ) -> impl Future<Output = Result<SegmentPage, SegmentListError>> + Send {
        std::future::ready(self.recordings.list(camera, from, to, limit, cursor))
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl UserStore for World {
    async fn list(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        Ok(lock(&self.db).users.clone())
    }

    async fn find(&self, id: UserId) -> Result<Option<UserRecord>, AuthStoreError> {
        Ok(lock(&self.db).users.iter().find(|u| u.id == id).cloned())
    }

    async fn set_preferences(
        &self,
        _: &SessionDigest,
        id: UserId,
        preferences: &UiPreferences,
        _: UnixMs,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        let mut db = lock(&self.db);
        Ok(match db.users.iter_mut().find(|u| u.id == id) {
            Some(u) => {
                u.preferences = *preferences;
                ChangeOutcome::Changed
            }
            None => ChangeOutcome::NotFound,
        })
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl SessionStore for World {
    async fn find(&self, digest: &SessionDigest) -> Result<Option<SessionRecord>, AuthStoreError> {
        Ok(lock(&self.db)
            .sessions
            .iter()
            .find(|s| s.digest.ct_eq(digest))
            .cloned())
    }

    async fn find_authenticated(
        &self,
        digest: &SessionDigest,
    ) -> Result<Option<SessionRecord>, AuthStoreError> {
        if self.revalidation_fails.load(Ordering::SeqCst) {
            return Err(AuthStoreError::Unavailable);
        }
        SessionStore::find(self, digest).await
    }

    async fn insert_for_login(
        &self,
        login: &LoginInsert,
        _now: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        let mut db = lock(&self.db);
        let unchanged = db.users.iter().any(|u| {
            u.id == login.session.user_id
                && !u.disabled
                && u.password_changed_at == login.expected_password_changed_at
        });
        if !unchanged {
            return Ok(InsertOutcome::UserChanged);
        }
        if let Some(revoked) = &login.revoke {
            db.sessions.retain(|s| !s.digest.ct_eq(revoked));
        }
        db.sessions.push(login.session.clone());
        Ok(InsertOutcome::Inserted)
    }

    async fn delete(&self, digest: &SessionDigest) -> Result<bool, AuthStoreError> {
        let mut db = lock(&self.db);
        let before = db.sessions.len();
        db.sessions.retain(|s| !s.digest.ct_eq(digest));
        Ok(before != db.sessions.len())
    }

    /// `last_seen` moves forward, never back.
    async fn flush_last_seen(&self, seen: &[SessionUse]) -> Result<(), AuthStoreError> {
        let mut db = lock(&self.db);
        for usage in seen {
            for s in &mut db.sessions {
                if s.digest.ct_eq(&usage.digest) && usage.at.as_i64() > s.last_seen.as_i64() {
                    s.touch(usage);
                }
            }
        }
        Ok(())
    }

    async fn count_active(&self, now: UnixMs) -> Result<Vec<(UserId, u32)>, AuthStoreError> {
        let mut counts = BTreeMap::<UserId, u32>::new();
        for s in lock(&self.db).sessions.iter().filter(|s| !s.has_ended(now)) {
            let n = counts.entry(s.user_id).or_default();
            *n = n.saturating_add(1);
        }
        Ok(counts.into_iter().collect())
    }

    async fn prune_expired(&self, _now: UnixMs) -> Result<u64, AuthStoreError> {
        Ok(0)
    }
}

#[cfg(test)]
#[path = "world_tests.rs"]
mod tests;
