# 0007. Event model, event engine and the event WebSocket

- Status: proposed
- Date: 2026-11-29
- Ticket: #273 (epic #17)

Examples use camera ids such as `cam-a` and no addresses (ARCH-7). Vendor channel names (Baichuan, ONVIF PullPoint,
Dahua CGI) are protocol facts from ADR 0002, not site facts. Every measurement below used synthetic data on a scratch
project outside the repository; the commands and numbers are in "Measurements" and the scratch files were removed.

## Context

Epic #17 needs events: a record of "something happened on camera X from T1 to T2" that the timeline, the event feed, the
recap and integrations are built on. Requirement R7 (plan): a camera event is visible as a Wardenlens event within 2 s.
The raw material is four unlike signal formats (ADR 0002 sections 2 to 4: Baichuan MSG 33 transitions, Dahua
`Start`/`Stop`, ONVIF PullPoint state booleans, with hdipc having none), each of them level or transition based, each
with its own failure modes (lost `Stop`, reconnect, flapping, a stuck level). The questions: what an event is, where the
logic lives, how time is kept, what is stored and for how long, and how events reach clients.

Forces:

- ADR 0002 section 1 and the camera TOML notes: camera clocks are not trustworthy (Baichuan `timeStamp` was always 0,
  Tapo `UtcTime` is the camera clock); stamp arrival. ADR 0005 section 2 already fixes the wall-clock arrival rule for
  segments, so events and recordings share one time line.
- The wall clock can step (ADR 0005 section 2 clock rules); deadlines must not depend on it. `core::time` already has
  both a wall `Clock` and a `MonotonicClock`.
- ADR 0004 section 1 and 8: `core` is pure, ports are traits using `fn ... -> impl Future + Send` with generics, adapters
  live in I/O crates, `api` receives everything from `cli` as generics, never `dyn`.
- ADR 0004 section 9 hand-written accept loop and its limits apply to a long-lived WebSocket too.
- A camera is untrusted input (SEC-2/3): a hostile or broken device must not be able to grow memory, flood the
  broadcast or fill the database without bound.
- Existing code this touches: `wardenlens_core::catalogue::{EventKind, EventSource}` (the catalogue `[[events]]` kind set
  and channel set), `core::connection` (`Event` is that module's state machine input; the name is taken),
  `index` migrations 1 to 4 (gapless, append-only, `migrate.rs`), `segments` (ADR 0005 section 5), the storage task
  (`wardenlens-cli::wiring::storage_task`, a blocking thread on a fixed interval), the accept loop
  (`wardenlens-cli::wiring::http`, `auto::Builder::serve_connection`, no upgrades today).

## Owner rulings that apply (2026-11-28, binding, reflected exactly)

- UI login amends ADR 0004 section 9: sessions, Argon2id, admin/viewer roles, CSRF, throttling, optional rustls TLS;
  tokens keep working. **This ADR does not design that.** It requires only that the WebSocket route authenticates through
  the same principal extractor as the REST routes, whatever credentials that extractor accepts (section 9).
- Vendor cloud accounts amend ADR 0002 section 4: any vendor cloud account the user opts into, with a generic
  vendor-account model and credentials in the vault. Nothing here depends on it: an event source is a channel (section 2)
  and a cloud-delivered event, if one is ever added, is one more channel value behind the same port.
- Live video: fMP4 over WebSocket for internet clients, and HTTP streaming on the local network (the ruling's words). This ADR decides only
  the **event** socket and the WebSocket plumbing both share (dependency, accept-loop change, limits); the video framing
  is the live-video ADR's. The envelope reserves a `type` namespace so one socket can later carry other message types
  (section 9), and states what the video work must not break.

## Options

1. **Pure engine in `wardenlens-core`** consuming `RawSignal { camera, kind, source, state, at }` and emitting
   opened/updated/closed transitions; `EventSource` and `EventStore` ports in core per ADR 0004 section 1 (amends ADR 0002
   "Consequences", which put the trait in a non-core crate). Pros: one tested state machine; cross-source merge is
   possible because all sources of a camera meet in one place; the same engine takes the Phase 3 GPU detector and
   two-signal alarms unchanged; time is an input, so tests are deterministic (TEST-6); adapters stay thin. Cons: the
   engine needs an orchestrating task (an I/O crate) and a port for each of its edges.
2. **One engine per driver crate, each emitting finished events.** Rejected. The hold/merge/maximum rules would exist four
   times and drift (ADR 0002 already shows four different transition shapes); a finished event is only known after the
   hold, so the start could not be pushed at once (R7); two channels of one camera cannot merge, because they never meet;
   and the Phase 3 GPU source would need a fifth copy. Each copy would also need its own wall/monotonic time handling.
3. **Store raw signals only and derive events at query time.** Rejected. Live push (R7) needs the state machine running
   anyway, so the derivation would exist twice or the live path would not exist; every list query would re-run a state
   machine over an unbounded signal history (flapping cameras produce the most rows); the connection-loss and
   restart semantics (section 5) are facts about the moment they happened that raw rows cannot reproduce; and the raw
   table is the one a hostile camera can grow fastest. Retroactive re-tuning of hold times, its one real advantage,
   is not worth that.
4. **Persist an event only when it closes** (keep open events in memory). Rejected: a crash loses the whole open event
   and the timeline would not show an event that is in progress; a row from the start also lets the open state survive a
   restart as an honest `restart` close (section 5).

## Decision

Option 1, with the parameters below. The ticket's recommendation is followed except for three named deviations,
each argued where it occurs: the port is named `SignalSource` (section 2, a name clash), deadlines use the monotonic
clock while stored times use the wall clock (section 3), and expired events are pruned by the events service on its own
timer instead of by the storage tick (section 8).

### 1. What an event is

An **event** is one contiguous period during which one camera reported one **kind** of activity, from at least one
**source** (channel).

| field | type | meaning |
|---|---|---|
| `id` | `EventId(u64)` | allocated by the engine (section 4), never reused (AUTOINCREMENT in the table) |
| `camera` | `CameraId` | the registry id (ADR 0005 section 5 `cameras.id`) |
| `kind` | `EventKind` | one kind; two kinds on one camera at once are two events (no cross-kind merge, see below) |
| `sources` | set of `EventSource` | **every** source that was active at any time in the event (a union, never shrinks) |
| `started_at` | `UnixMs` | wall-clock arrival of the first `Active` signal that opened it |
| `ended_at` | `Option<UnixMs>` | `None` while open; wall-clock arrival of the last `Inactive` (reason `stopped`) or of the forced close |
| `end_reason` | `Option<EndReason>` | `None` while open; see below |
| `updated_at` | `UnixMs` | last time the engine or the service heartbeat touched the event (crash recovery, section 5) |

**Open** means `ended_at` is `None`. **Closed** means it is set together with `end_reason`.

`EndReason` (stored code in parentheses; append-only):

| code | name | when | `truncated` |
|---|---|---|---|
| 1 | `stopped` | the last active source went inactive and the hold time passed | false |
| 2 | `max_duration` | the event was open for `events.max_open_secs` | true |
| 3 | `source_lost` | the last active source's connection dropped | true |
| 4 | `restart` | the service stopped (graceful) or the row was found open at start-up (crash) | true |

`truncated` is derived (`end_reason != stopped`); it is not stored. A truncated event says "it lasted at least this
long"; clients must not read its `ended_at` as the end of the activity.

**Kinds.** The kind set is the catalogue's `EventKind` (`motion`, `person`, `vehicle`, `intrusion`, `line_cross`,
`tamper`, `smart_event`, `client_disconnect`) plus one new variant, **`animal`** (the ticket's set; Reolink reports
`dog_cat` in `GetAiState`, ADR 0002 section 2, but no camera in the evidence sends it yet, so the catalogue gains the
variant and no entry uses it until observed). `client_disconnect` is **not** an event kind: it is a client-presence signal
(ADR 0002 section 3) and drivers must not emit it as a `RawSignal`; the engine rejects it with a counted drop. It stays in
the catalogue enum because the catalogue describes what a camera sends, not what Wardenlens stores. Stored codes:

| code | kind | | code | kind |
|---|---|---|---|---|
| 1 | `motion` | | 5 | `intrusion` |
| 2 | `person` | | 6 | `line_cross` |
| 3 | `vehicle` | | 7 | `tamper` |
| 4 | `animal` | | 8 | `smart_event` |

The code is assigned by an exhaustive `match` in the index crate, so a new `EventKind` variant fails to compile until it
gets a code, and `CHECK (kind BETWEEN 1 AND 8)` is widened by a later migration, never by editing this one. A table test
over `EventKind::ALL` (TEST-9) must prove code, `as_str` and CHECK range agree.

**Sources.** The channel set is the catalogue's `EventSource` (`onvif`, `baichuan`, `cgi`). Stored as a bitmask:
`onvif` = 1, `baichuan` = 2, `cgi` = 4, 8 is reserved for the Phase 3 analysis source (out of this ADR). The bitmask is
`CHECK (sources BETWEEN 1 AND 15)`.

**No cross-kind merge.** A person event is not folded into the motion event that is open at the same time: the cameras
send them as separate signals with separate lifetimes (ADR 0002 section 4: Tapo `IsMotion` and `IsPeople` are
independent), and collapsing them would lose the person start time. The UI groups by overlap if it wants to. A kind with a
stronger meaning does not close a weaker one either.

### 2. Ports and where they live

All in `wardenlens-core`, module `events` (pure, no I/O, no tokio; ARCH-1). Names that collide with existing core names
are module-qualified and not re-exported under their bare name at the crate root (`connection::Event` exists).

**Naming deviation.** The ticket calls the source port `EventSource`, but `catalogue::EventSource` already exists in core
as the channel enum (`Onvif`, `Baichuan`, `Cgi`) and is used by the catalogue TOML. This ADR keeps that enum as the
channel type and names the port **`SignalSource`**. The ADR 0002 "Consequences" bullet ("behind one `EventSource` trait")
is therefore amended: the trait is `SignalSource`, it lives in `wardenlens-core`, and the adapters implement it.

```rust
/// What a driver hands the engine. Stamped by the driver at the moment the bytes were read (section 3).
pub struct Arrival { pub wall: UnixMs, pub mono: MonoMs }

pub enum SignalState { Active, Inactive, Pulse }   // Pulse = Active and Inactive at the same instant

pub struct RawSignal {
    pub camera: CameraId,
    pub kind: EventKind,          // never ClientDisconnect
    pub source: EventSource,
    pub state: SignalState,
    pub at: Arrival,
}

pub enum SourceItem {
    Signal(RawSignal),
    Connected { camera: CameraId, source: EventSource, at: Arrival },
    Lost      { camera: CameraId, source: EventSource, at: Arrival },
}

pub trait SignalSource {
    /// Waits for the next item. Drivers reconnect themselves (ADR 0002 consequences), so this returns
    /// `Err` only for a permanent failure (credentials refused, source not supported).
    fn next(&mut self) -> impl Future<Output = Result<SourceItem, SourceError>> + Send;
}
```

One `SignalSource` instance serves one `(camera, channel)`. `SourceError` carries the observed cause (ERR-6) and no
credential, host or payload (SEC-6). `Lost` is emitted **at the first failure** of the connection, not after the retry
budget of ADR 0002 section 5: the point of the message is "a `Stop` may have been missed", which is true from the first
dropped read. `Connected` is emitted when the subscription is live again; the camera's initial state messages (ONVIF
`Initialized`, the Baichuan first push) follow as ordinary signals.

```rust
pub trait EventStore {            // writes; implemented by wardenlens-index
    type Error: std::error::Error;
    fn apply(&self, t: &Transition) -> impl Future<Output = Result<(), Self::Error>> + Send;   // idempotent by id
    fn touch(&self, ids: &[EventId], at: UnixMs) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn recover_open(&self, now: UnixMs) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn next_id(&self) -> impl Future<Output = Result<EventId, Self::Error>> + Send;
    fn prune(&self, policy: &PrunePolicy, now: UnixMs) -> impl Future<Output = Result<PruneReport, Self::Error>> + Send;
}
pub trait EventLister {           // reads; implemented by wardenlens-index, consumed by api
    fn list(&self, f: &EventFilter, limit: usize, cursor: Option<&EventCursor>)
        -> impl Future<Output = Result<EventPage, EventListError>> + Send;
    fn get(&self, id: EventId) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send;
}
pub trait EventFeed {             // one subscriber's view of the live transitions; implemented by wardenlens-events
    fn recv(&mut self) -> impl Future<Output = Result<Transition, FeedError>> + Send;   // FeedError::{Lagged(n), Closed}
}
pub trait EventSubscribe { type Feed: EventFeed + Send; fn subscribe(&self) -> (Self::Feed, Vec<Event> /* open events now */); }
```

The error types follow ADR 0005's `SegmentListError` pattern (no row data in the text, SEC-6); the implementing ticket
adds a test per variant (P6). Core cannot name `tokio::sync::broadcast`, hence the `EventFeed` trait: the tokio type is
wrapped in the events crate and `api` only sees the trait, so handlers and the WebSocket task are testable with a fake
feed (ADR 0004 section 8, ARCH-3).

`EventSubscribe::subscribe` returns the receiver and the open-event snapshot **atomically** (one lock; the engine task
holds the same lock when it publishes), so a snapshot never misses a transition or repeats one (section 9).

**Crates.** `core` gets module `events` (types, the engine, the ports). The adapters are new or existing I/O crates, each
created by the ticket that needs it (ADR 0004 section 8): ONVIF PullPoint in the existing `wardenlens-onvif`; Reolink
Baichuan in a new `wardenlens-baichuan`; Dahua CGI in a new `wardenlens-dahua`; the orchestrating service (section 6) in
a new **`wardenlens-events`** crate (depends on `core` only, tokio `rt`, `sync`, `time`); `index` implements `EventStore` and
`EventLister`; `api` consumes `EventLister` and `EventSubscribe` by generics; `cli` wires them. This amends ADR 0004
section 8's crate map by reference (rows added, direction rules unchanged: adapters do not depend on each other).

### 3. Time base

- **Stored times are wall-clock arrival, UTC Unix milliseconds, as `UnixMs`** (2000-01-01 to 2099-12-31, the bounds of the
  `segments` CHECKs). Camera times (`timeStamp`, `UtcTime`, Dahua parts have none) are discarded. This matches ADR 0002
  section 1 and ADR 0005 section 2, so an event's interval can be joined to `segments` without translation.
- **Deadlines use the monotonic clock** (`MonoMs`): the hold time, the maximum open duration and the rate limit are all
  computed from `Arrival::mono`. This is the first deviation from the ticket text ("`now` as input"): the engine takes
  **both** values in every input. Reason: a forward wall step (NTP at first sync, ADR 0005 section 2 clock rules) would
  otherwise fire every hold at once or, if it stepped back, freeze them. Prototype scenario S5 below is that case.
- **Arrival is stamped by the driver, immediately after the read that completed the message** and before parsing or any
  other `.await`, from the `Clock` and `MonotonicClock` ports. The engine never reads a clock.
- **Clamping.** `ended_at = max(wall_of_the_closing_input, started_at)`, then `min(that, started_at + 3,600,000 ms)`.
  The first bound keeps `ended >= started` after a backward step; the second keeps the stored duration within the
  CHECK even if the wall clock jumped forward by hours while the event was open. The stored duration of a truncated event
  after a step is therefore wrong by design and bounded; the monotonic deadline still closed it on time.
- A wall time outside the year-2000 to 2099 range makes the signal unconstructable (`UnixMs::new` fails): the driver
  drops it and counts it, the same hold-off as ADR 0005 section 2.
- Events and recordings correlate by wall time only. Segment `started_at_ms` is the arrival of its first frame, so a
  segment that starts at or before an event's `started_at` and ends after it contains the picture; no pre-roll is stored
  in the event (the recap/clip features read earlier video from the recordings, ADR 0005).

### 4. The engine (pure state machine)

```rust
pub struct Engine { /* policy + per-(camera, kind) state; no clock, no I/O */ }
pub enum EngineInput { Signal(RawSignal), Lost{..}, Tick(Arrival), Shutdown(Arrival) }   // Connected needs no engine step
impl Engine {
    pub fn new(policy: EnginePolicy, first_id: EventId) -> Self;
    pub fn step(&mut self, input: EngineInput, out: &mut Vec<Transition>);   // pushes at most a few; never blocks
}
pub struct Transition { pub seq: u64, pub change: Change /* Opened|Updated|Closed */, pub event: Event }
```

`Transition` carries the **whole event** (self-contained for the store, the WebSocket and the tests). `seq` is a
`u64` counter from 1, reset at each process start (section 9 explains why that is enough).

**Policy (defaults and bounds; config keys in section 11).**

| parameter | default | bounds | meaning |
|---|---|---|---|
| `hold` | 5 s | 0 to 60 s | after the last active source goes inactive, wait this long before closing; an `Active` of any source of that key within the hold cancels it (flap merge) |
| `max_open` | 600 s | 30 s to 3,600 s | an event open this long on the monotonic clock is closed as `max_duration` |
| tick | 250 ms | constant | the service calls `Tick` this often; a deadline fires at most one tick late |
| open-rate bucket | burst 30, one token per 10 s | constants | per camera, all kinds together; see rule 7 |

Why 5 s: ADR 0002 section 2 measured Baichuan `MD` to `none` at 2 to 12 s with one push per transition, so activity that
pauses for a moment produces a short `none` gap; ONVIF Tapo toggles `IsMotion` on its own cadence (277 `Motion` lines in
three short watches). Five seconds merges the common stutter without making the end of an event feel late; it is a
default, not a measured optimum (open risk 3). Bounds: 0 is allowed (no merging) for tests and for operators who want raw
edges; 60 s is where an event stops matching what a viewer would call one.

State is per key `(camera, kind)`: `active` (bitmask of sources currently reporting `Active`), and when an event is open:
its id, `seen` (the stored `sources` union), `started` (wall and mono), an optional hold deadline (mono) with the wall time
of the stop that started it, and a `latched` flag. The number of keys is at most `cameras x 8`, so state is bounded by the
registry, not by the device.

**Rules** (each is a scenario in the table below; the implementing ticket takes the table as its test list):

1. **`Active` from source s.** Add s to `active`. No event open: open one at once, with no start delay (this is what makes
   R7 hold by construction, section 10), `sources = {s}`, emit `Opened`. Event open and in its hold: cancel the hold. If s
   is not in `seen`, add it and emit `Updated`; otherwise emit nothing (a repeated `Active` is free, so a flapping device
   cannot flood the feed).
2. **`Inactive` from s.** Remove s from `active`. If `active` is now empty and an event is open and not already holding,
   start the hold: deadline `at.mono + hold`, remember `at.wall`. Otherwise nothing. `Inactive` with no event open is ignored
   (ONVIF `Initialized` with `IsMotion=false` is exactly this).
3. **`Pulse`** is `Active` followed by `Inactive` at the same arrival (for vendor signals with no end, for example a
   one-shot intrusion notification). It opens, holds for `hold`, closes as `stopped`.
4. **`Tick`.** For each key: a hold whose deadline has passed closes the event: `ended_at = the stop's wall time`
   (clamped, section 3), reason `stopped`, emit `Closed`. **The hold does not extend the event**: the stored end is the
   moment the camera said stop, not stop plus hold. Else, if `at.mono - started.mono >= max_open`: close with
   `ended_at = at.wall` (clamped), reason `max_duration`, emit `Closed`, and set `latched`.
5. **Latch.** After a `max_duration` close the key stays latched while its sources are still `Active`: further `Active`
   signals are ignored and **no new event opens** until the key sees an `Inactive` that empties `active` (the latch clears)
   and then a fresh `Active`. A level that never ends (a lost `Stop` over a connection that did not drop, a firmware bug)
   therefore produces one truncated event, not one every ten minutes. The cost: a genuinely continuous 40 minute activity
   is reported as the first ten minutes. That is accepted and visible (`truncated`); it can be revisited (open risk 4).
6. **`Lost` from source s on camera c.** Remove s from `active` of every key of c. For each such key whose `active`
   became empty and whose event is open (including a hold in progress, and not latched): close it **at once**, no hold,
   `ended_at = at.wall` (clamped), reason `source_lost`. A key with another source still active keeps its event open.
   A latched key whose sources are gone is unlatched. `Lost` for a source that was not active changes nothing.
7. **Rate limit.** Opening an event takes a token from the camera's bucket (burst 30, refill one token per 10 s of
   monotonic time, so at most 360 opens per camera per hour sustained). With no token the `Active` is dropped, counted
   (`events_dropped_rate`) and logged at most once per minute per camera. This bounds what a hostile camera can put into
   the database to 360 rows/hour/camera on top of the row cap (section 8); without it the 5 s hold alone allows about 720
   per kind-hour.
8. **`Shutdown`.** Close every open event as `restart` with `ended_at = at.wall` (clamped), emit `Closed`.
9. **Rejected input.** `ClientDisconnect` as a kind, a camera the service has no source for, and an out-of-range wall
   time are rejected by the service/driver before the engine and counted; the engine itself treats an unknown input as a
   no-op (no panics, ERR-1).

**Scenario table (also the prototype's assertions, see "Measurements").** `hold` = 5 s, `max_open` = 600 s, times in ms.

| id | input sequence (wall = mono unless stated) | transitions |
|---|---|---|
| S1 flap | A active 0; A inactive 1,000; A active 3,000; A inactive 4,000; tick 8,999; tick 9,000 | `Opened` at 0; nothing until 9,000; `Closed` `ended_at=4,000` `stopped`; one event |
| S2 two sources | A active 0; B active 1,000; A inactive 2,000; tick 60,000; B inactive 61,000; tick 66,000 | `Opened{A}`; `Updated{A,B}`; no close at 60,000 (B still active); `Closed{A,B}` `ended_at=61,000` |
| S3 max then latch | A active 0; tick 599,999; tick 600,000; A active 601,000; tick 1,300,000; A inactive; A active | `Opened`; none; `Closed` `max_duration`; ignored (latched); no second close; then `Opened` (id 2) at the fresh `Active` |
| S4 source lost | A and B active on `cam-a`, A active on `cam-b`; A lost on `cam-a` | the A-only event of `cam-a` closes `source_lost` at once; `cam-b` untouched; with B also active, `cam-a` stays open (`Opened`, `Updated`, nothing more) |
| S5 wall step | A active at wall 0; A inactive at wall 7,200,000 / mono 10,000; tick mono 15,000 | `Closed` `ended_at = 3,600,000` (clamped), closed on the monotonic deadline |
| S6 stray stop | A inactive with nothing open; tick | nothing |

Further cases the implementing ticket must add (TEST-6/8/9): backward wall step (`ended >= started`), a hold of 0, two
sources stopping within the same tick, `Lost` during a hold, `Lost` on a latched key, rate bucket exhaustion and refill, a
camera with all eight kinds open at once, and a property test (TEST-9) that for any signal sequence the number of open
events per key is at most one, `ended >= started`, `seq` strictly increases, `sources` never shrinks, and every `Opened`
is followed by exactly one `Closed` once the input stops and a tick passes `max_open`.

### 5. Crash and restart

The row exists from `Opened` (option 4 rejected). The service writes `updated_at` of every open event every **30 s**
(`touch`, a bounded batch of at most `cameras x 8` ids; it publishes nothing). At start-up, **before** any driver starts,
`recover_open(now)` closes every row with `ended_at_ms IS NULL` as `ended_at = min(updated_at, started_at + 3,600,000)`,
reason `restart`, so a crash costs at most 30 s of end-time accuracy and no event stays "open" forever. A graceful
stop feeds `Shutdown` first (rule 8) and then drains the store queue. `next_id` seeds the engine counter from
`sqlite_sequence` (`AUTOINCREMENT` keeps the high-water mark even after every row is pruned), so ids are not reused
across restarts. An event that was in progress when the service restarted shows as two events (the `restart` one and a new
one at the next `Active`); a camera that does not repeat its state after a reconnect (Dahua has no initial state, ADR 0002
section 3) loses the remainder of that activity (open risk 5).

### 6. The service (`wardenlens-events`)

One task owns the engine. It reads one bounded `mpsc` (capacity **1024**) fed by one task per `(camera, channel)` source,
ticks every 250 ms (`MissedTickBehavior::Delay`) and for each transition does, **in this order**:

1. `broadcast::send` of the transition (the broadcast is first so that R7 never waits for the disk);
2. `EventStore::apply(...).await`. A failure is logged (error, no row data), counted (`events_store_errors`) and raises a
   health warning; the event stays in memory and in the snapshot, but a closed event whose write failed is not in the
   history. `apply` is idempotent by `id`, so a retry after a transient fault is safe; the service retries each failed
   write up to 3 times with 100 ms, 400 ms and 1.6 s spacing and then drops it.

Because step 1 precedes step 2, a client that receives `opened` and immediately asks `GET /api/v1/events/{id}` may get a
404 for a few milliseconds. This is documented, not hidden: the WebSocket event is the authority for live state.

Drivers `send().await` into the `mpsc`: a full queue pauses that driver's task (not the video path, which is a different
task, ADR 0002 section 5 for hdipc), and the engine does O(1) work per input, so the queue does not fill unless the store
stalls for seconds. The 1024 bound is the memory bound; there is no unbounded channel anywhere. The service also owns the
30 s `touch` and the prune timer (section 8) and stops on the same shutdown signal as the accept loop.

### 7. Driver mapping (how vendor messages become `RawSignal`)

The mapping belongs to the adapter ticket; it is fixed here so engine and adapters agree on meaning. "Observed" means
seen live in ADR 0002; everything else is as documented there, unverified.

| channel | vendor message | `RawSignal` |
|---|---|---|
| Baichuan (MSG 33 `AlarmEvent`) | `status` `MD` / `none` | `motion` `Active` / `Inactive` (observed) |
| | `AItype` `people` / not `people` | `person` `Active` / `Inactive` (**not observed**, ADR 0002 open risk 1, #78) |
| | `AItype` `vehicle`, `dog_cat` | `vehicle`, `animal` likewise (**not observed**) |
| | `timeStamp`, `recording` | ignored (always 0 in the captures) |
| Dahua CGI `eventManager` | `Code=VideoMotion;action=Start` / `Stop` | `motion` `Active` / `Inactive` (observed) |
| | `VideoMotionInfo`, `RtspSessionDisconnect`, anything else | not an event; counted as `ignored` |
| ONVIF PullPoint | `RuleEngine/CellMotionDetector/Motion` `IsMotion` | `motion` (observed) |
| | `.../PeopleDetector/People` `IsPeople` | `person` (observed true and false) |
| | `Intrusion`/`IsIntrusion`, `LineCross`/`IsLineCross`, `Tamper`/`IsTamper`, `TPSmartEvent`/`IsTPSmartEvent` | `intrusion`, `line_cross`, `tamper`, `smart_event` (advertised, never triggered) |
| | `PropertyOperation` `Initialized` and `Changed` | treated alike: the boolean decides `Active`/`Inactive` |
| | `UtcTime`, topics not listed | ignored (camera clock; unknown topics counted) |

A Baichuan message carries two facts (`status`, `AItype`); the adapter keeps the last value per kind and emits a signal
only when it changes, so the engine sees transitions. The ONVIF adapter must not sleep between `PullMessages` calls (R7,
section 10) and renews the subscription without emitting `Lost` (the camera's `Initialized` messages re-establish state).
Camera-supplied strings are never copied into an event; the kind is a closed enum, so a camera cannot inject text into the
feed or the database (SEC-2).

### 8. Storage: schema, retention, queries

`events` table in `wardenlens-index`, following ADR 0005 section 5 conventions (`STRICT`, no foreign key so removing a
camera does not delete history, no site-identifying column). **Migration number:** the migration list is gapless and
append-only (`migrate.rs`), and `main` is at version 4 today, so this migration is **5 if it merges first**; epic #17's
other schema changes (users, vendor accounts) may take 5 first, so the implementing ticket takes the next free number at
rebase and the content below is number-independent. The `PRAGMA user_version` line is the last statement, as in 1 to 4.

```sql
CREATE TABLE events (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  camera_id     TEXT    NOT NULL CHECK (length(camera_id) BETWEEN 1 AND 32),
  kind          INTEGER NOT NULL CHECK (kind BETWEEN 1 AND 8),
  sources       INTEGER NOT NULL CHECK (sources BETWEEN 1 AND 15),
  started_at_ms INTEGER NOT NULL CHECK (started_at_ms BETWEEN 946684800000 AND 4102444799999),
  ended_at_ms   INTEGER,
  end_reason    INTEGER CHECK (end_reason IS NULL OR end_reason BETWEEN 1 AND 4),
  updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms BETWEEN started_at_ms AND 4102444799999),
  CHECK ((ended_at_ms IS NULL) = (end_reason IS NULL)),
  CHECK (ended_at_ms IS NULL OR ended_at_ms - started_at_ms BETWEEN 0 AND 3600000)
) STRICT;
CREATE INDEX events_camera_start ON events (camera_id, started_at_ms, id);
CREATE INDEX events_start        ON events (started_at_ms, id);
CREATE INDEX events_open         ON events (camera_id) WHERE ended_at_ms IS NULL;
```

The CHECKs and the plans below were run against SQLite 3.46.1 with synthetic rows (see "Measurements"): the schema
rejects a kind outside 1 to 8, a zero source mask, an end without a reason, `ended < started`, a 2 hour duration and a
1999 start. The 3,600,000 ms duration bound equals the top of the `max_open` range (section 4), which is why
`max_open_secs` may not exceed 3,600. There are no unique constraints: ids are engine-allocated and rows are
inserted by `apply` with `INSERT ... ON CONFLICT(id) DO UPDATE` limited to the mutable columns (`sources`, `ended_at_ms`,
`end_reason`, `updated_at_ms`) and never touching `camera_id`, `kind` or `started_at_ms`. Size: about 60 bytes of data and
three index entries, roughly 200 bytes a row; the 100,000-row default cap is about 20 MB.

**Retention** (`EventStore::prune`, run by the events service every 300 s, at most 1,000 rows deleted per statement, looped
until a statement deletes fewer or 10 statements ran). A **closed** event is deleted when any of these holds; an open
event is never pruned:

1. **Recording rule (the ticket's rule).** Its camera has at least one segment and the event's `ended_at_ms` is before the
   `started_at_ms` of the camera's **oldest remaining segment** (`SELECT MIN(started_at_ms) FROM segments WHERE
   camera_id = ?`, which is the first entry of the `segments_camera_start` index). An event whose video is gone from every
   tier is history without a picture; it goes when the picture goes. The segment `NULL` case (no segments yet) is
   deliberately not matched, so a new camera or a stopped recorder does not wipe its events.
2. **Age rule.** `ended_at_ms` is older than `events.max_age` (default 30 days, 1 to 365 days). This is what bounds the
   table for a camera with no segments and for a recorder that never runs.
3. **Row cap.** If more than `events.max_rows` (default 100,000, 1,000 to 1,000,000) closed rows remain, delete oldest
   by `(started_at_ms, id)` until under the cap.

Prune is **not** run by the storage tick (second deviation). The storage task is a blocking thread that owns the segment
index and `tier` writes and is generic over file and usage ports (`StorageLoop<I, F, U>`); making it depend on an event port
would couple `storage` to events for a query whose only input is a `MIN(started_at_ms)` read, and an event outliving an
eviction by up to five minutes costs nothing. The rule still reads exactly the thing the storage tick changes (the segment
rows), through SQL on the same database. A pinned-clip feature (plan: "event clips can be pinned") will add a `pinned`
column in a later migration and exclude pinned rows from rules 1 and 3; this ADR does not design pins.

**List query** (`EventLister::list`, for `GET /api/v1/events`): keyset order `started_at_ms DESC, id DESC`; the plan with a
camera filter is `SEARCH events USING INDEX events_camera_start (camera_id=? AND started_at_ms<?)` and without one
`events_start`; open events by `events_open`. The cursor is opaque, at most 256 bytes, and bound to the filter that issued
it (as ADR 0005's segment cursor is bound to a camera); a malformed or foreign cursor is a client error, not a 500.

### 9. The WebSocket

**Route and auth.** `GET /api/v1/ws` with an `Upgrade: websocket` request (HTTP/1.1; HTTP/2 extended CONNECT is out, the
server is http1 only, ADR 0004 section 9). Authentication happens **before** the upgrade through the same principal
extractor as the REST routes (today: `Authorization: Bearer wl_...`; later: sessions, per the owner ruling and its ADR).
Rules that hold whatever credential is used:

- Credentials are **never** accepted in the URL (query string) or in `Sec-WebSocket-Protocol`: both end up in logs, history
  and proxies. A browser cannot set `Authorization` on a WebSocket, so the browser UI is served by the session mechanism
  (a cookie); scripts and integrations use the header.
- A cookie-authenticated upgrade **must** carry an `Origin` that equals the request's own origin (the `Host` header with
  the scheme the listener serves) or an operator-configured allow list (the UI ADR owns that key); a missing or foreign
  `Origin` on a cookie-authenticated upgrade is `403`. (Cross-site WebSocket hijacking: WebSockets are not covered by the
  same-origin policy and cookies are attached automatically.) Header-token requests are not browser-forgeable and need no
  `Origin` check.
- The principal is **re-validated every 30 s** while connected (token revoked, session expired, role changed); a failure
  closes the socket with code **4401** (application range). Both `admin` and `viewer` roles may read events.

**Limits (constants unless noted).**

| limit | value |
|---|---|
| open event sockets | 16 (`api.ws_max_connections`, 1 to 256); each holds one of the 256 connection-semaphore permits (ADR 0004 section 9) for its lifetime; the 17th upgrade gets `503` |
| inbound | no client data message is accepted: any text or binary frame closes the socket with **1008**; control frames only; max inbound frame 125 bytes |
| outbound message | at most 4 KiB (an event message is about 250 bytes; the snapshot is split, below) |
| ping / pong | server `Ping` every 20 s; no `Pong` within 10 s closes the socket |
| slow client | a write that does not complete in 5 s closes the socket with **1013** (try again later) |
| lifetime | none beyond the re-validation; closes on server shutdown with **1001** |

**Shutdown and the accept loop (what the live-video work must keep).** `wardenlens-cli::wiring::http` serves connections with
`auto::Builder::serve_connection`; an upgrade needs `serve_connection_with_upgrades` (hyper-util 0.1.21 has it), and
`header_read_timeout` / the idle timeout stop applying once the connection is upgraded. The WebSocket task therefore
carries its own timeouts (the table) and **must observe the shutdown signal itself**, because `GracefulShutdown::watch`
does not see an upgraded socket. The implementing ticket adds an integration test with 16 sockets plus one stuck socket
across a graceful shutdown (it must finish within `limits.grace`).

**Dependency (new; Owner actions).** axum's `ws` feature is `["dep:hyper", "tokio", "dep:tokio-tungstenite", "dep:sha1",
"dep:base64"]` (read from the cached `axum-0.8.9` manifest), with `tokio-tungstenite = "0.29.0"` and, notably,
`sha1 = "0.10"` while the workspace lock has `sha1 0.11.0`: a second `sha1` (and its `digest` chain) enters the tree; the
deny policy is `multiple-versions = "warn"`, so it is a warning, not a failure. `tungstenite` is not in this host's cargo
cache, so **the unique-crate delta and the licence check could not be measured here** and no install was allowed; see
"Owner actions". Enable `ws` only in `wardenlens-api` (`default-features = false` kept) and set `max_message_size` and
`max_frame_size` explicitly to 4 KiB and 4 KiB (`WebSocketUpgrade::max_message_size` / `max_frame_size`, present in 0.8.9;
the tungstenite defaults of 64 MiB / 16 MiB are not acceptable, SEC-2).

**Messages.** JSON text frames, UTF-8, one object per frame, every object has `"v": 1` and a `"type"`. Unknown `type`
values and unknown fields must be ignored by clients (forward compatibility; the live-video and health messages will
arrive as new types or on their own sockets).

Server to client:

```json
{"v":1,"type":"hello","epoch":1764410000123,"server_time":1764410000123,"seq":0}
{"v":1,"type":"snapshot","seq":0,"events":[ <event>, ... ],"more":false}
{"v":1,"type":"event","seq":42,"change":"opened","event":<event>}
{"v":1,"type":"resync","reason":"lagged"}
```

`<event>` is the REST object too (`started_at`/`ended_at` are UTC Unix ms integers like `/recordings`):

```json
{"id":4711,"camera":"cam-a","kind":"person","sources":["onvif","baichuan"],
 "started_at":1764410000123,"ended_at":null,"end_reason":null,"truncated":false}
```

`change` is `opened`, `updated` or `closed`; `end_reason` is `stopped`, `max_duration`, `source_lost` or `restart`.

**Connect sequence.** `hello`, then `snapshot` (all currently open events, at most `cameras x 8`; split into several
`snapshot` messages with `"more":true` on all but the last if one would exceed 4 KiB), then `event` messages. `seq` of the
snapshot is the `seq` of the last transition included, so the client applies only `event`s with a larger `seq`. `epoch` is the
process start time in wall ms: a changed `epoch` on reconnect means `seq` restarted, and the client must discard its state
and use the snapshot (and `GET /api/v1/events?from=` for history it missed while disconnected). Closed events are **not**
replayed over the socket: history is the REST list's job; the socket carries what is open now and what changes.

**Lag.** The feed is a `tokio::sync::broadcast` of capacity **256** transitions. A subscriber that falls behind gets
`RecvError::Lagged(n)` (measured below: the first `recv` after overflow returns `Lagged(6)` for capacity 4 and 10 sends, then
resumes with the oldest retained message). The socket task answers with `resync`, then a fresh `snapshot` taken
atomically with a new subscription (section 2), and continues. It never closes for lag, never buffers on the subscriber's
behalf, and the sender is never slowed by a subscriber (`send` does not block; with no subscriber it returns an error that
the service ignores, measured). At the bucket limit (rule 7) a camera makes at most 0.2 transitions per second (an open
and a close per 10 s), so 64 cameras make about 13 per second and 256 buffers about 20 s of that worst case; a lagging
client is a stalled client, not a normal one.

### 10. R7 (event visible within 2 s)

R7 starts when the event **happens in the camera**, and Wardenlens can only observe from its **arrival**. What this design
controls: no start debounce (an `Active` opens and broadcasts in the same engine step), no sleep between `PullMessages`
calls (a message that arrives between two calls waits only for the next call, a round trip of 6 to 9 ms, ADR 0002
section 4), push channels (Baichuan, Dahua) read continuously, and the broadcast and the write are off the hot path of one
another (section 6). The measured cost of the in-process part is below (the broadcast wake is about 0.2 microseconds,
p99, on this host; the engine step is a hash lookup and a few integer operations).

Budget (design values, not measurements except where marked): driver read to `Arrival` stamp 0 ms; engine step plus
broadcast under 1 ms; WebSocket write to a LAN client under 50 ms; **in-process arrival-to-client target 500 ms**, leaving
1.5 s for the camera and the network. **Not measured and not controllable here:** the camera's own delay between
detection and notification (no spike recorded detection-to-notify latency; ADR 0002 has push cadence but no detection
time). The acceptance test for R7 therefore has two parts: a CI test with fake sources that asserts arrival-to-WebSocket
frame under 500 ms (including under a full 1,024-item queue), and a live check by the PullPoint/Baichuan adapter tickets
that logs notify-minus-detect against a walk in front of a real camera; if a camera exceeds 1.5 s on its own, that camera
fails R7 for a reason this ADR cannot fix (open risk 1).

### 11. Config keys (`[events]`, whole seconds like the rest of the file)

| key | default | bounds |
|---|---|---|
| `events.hold_secs` | 5 | 0 to 60 |
| `events.max_open_secs` | 600 | 30 to 3,600 |
| `events.max_age_secs` | 2,592,000 (30 days) | 86,400 to 31,536,000 |
| `events.max_rows` | 100,000 | 1,000 to 1,000,000 |
| `api.ws_max_connections` | 16 | 1 to 256 |

Unknown keys are refused, as everywhere. The defaults are generic and the engine takes them as a value (ARCH-7); nothing
depends on the camera count or models. The constants in sections 4, 6 and 9 are not configurable in v1.

### 12. REST (`wardenlens-api`; details belong to the API ticket)

`GET /api/v1/events` follows `/recordings` (`wardenlens-api/src/recordings.rs`): `camera` (optional), `kind` (optional,
one value), `from`/`to` (RFC 3339, `from > to` is 400; selects events overlapping `[from, to)`, open events overlap
everything after their start), `limit` (default 100, 0 or more than 1,000 is 400, never clamped), `cursor` (opaque, 256
bytes at most), response `{ "events": [...], "next_cursor": ... }`. `GET /api/v1/events/{id}`: 404 if unknown. Read-only;
no mutating event route in this epic. Both routes and the WebSocket are in the committed OpenAPI snapshot
(`docs/openapi.json`, #280); the WebSocket message schemas are documented in the API ticket's rustdoc and a JSON-schema
test, because OpenAPI 3.1 does not describe WebSocket frames.

## Measurements

All on this host, synthetic data only, in directories made with `mktemp -d` under the session scratchpad and **removed
afterwards**; nothing contacted a camera, the NVR, docker or port 8080; no package was installed (cargo ran `--offline` on
the registry cache that already existed).

**M1. Broadcast latency and lag semantics** (what R7 and section 9 rest on). Project with `tokio = "=1.54.1"`
(`rt`, `sync`, `time`, `macros`), `cargo run --offline --release`. 10,000 messages of `(u64, Instant)` through
`broadcast::channel(256)`, one receiver task on a current-thread runtime, a `yield_now` between sends; latency is
`Instant::elapsed()` at `recv`:

```
latency n=10000 p50=128ns p99=209ns max=4657666ns
first recv: Err(Lagged(6))        # capacity 4, 10 sends, no recv before
second recv: Ok(6)
third recv: Ok(7)
send with no receivers: Err(SendError(1))
```

The 4.66 ms maximum is one outlier in one run (probably the first wake; not investigated) and is still two orders of
magnitude under the 500 ms in-process target. One run, one host: it shows the broadcast is not a latency risk; it is not a
benchmark. The lag line is what the `resync` rule uses (it also shows the receiver keeps its place: `Lagged(6)` then the
oldest retained value 6).

**M2. Engine rules.** A std-only prototype of sections 4 rules 1 to 6 (about 80 lines; the state machine, the clamp and
six scenario assertions), `rustc --edition 2021 -O engine.rs && ./engine`:

```
S1 flap merges into one event ended at the last stop: ok
S2 two sources merge, both recorded: ok
S3 max duration closes once, latched until the next edge: ok
S4 source loss closes only when no other source holds the event: ok
S5 forward wall step clamps ended_at to started_at + 1 h: ok
S6 stop without start is ignored: ok
```

This checks that the rules are consistent and terminating on these sequences; it is **not** the implementation and does
not exercise the rate limit, the touch/recovery path or sub-tick ordering (those are for the implementing ticket's tests).

**M3. Schema and queries.** Python `sqlite3` (SQLite 3.46.1), in-memory database, the DDL of section 8, a minimal
`segments` table with its `segments_camera_start` index, synthetic rows. Results: the eight accept/reject cases listed in
section 8 behave as stated; the prune statement
(`DELETE FROM events WHERE id IN (SELECT e.id FROM events e WHERE e.ended_at_ms IS NOT NULL AND (e.ended_at_ms <
(SELECT MIN(s.started_at_ms) FROM segments s WHERE s.camera_id = e.camera_id) OR e.ended_at_ms < ?) ORDER BY
e.started_at_ms, e.id LIMIT 1000)`) deleted the one closed event that ended before the first segment and kept the open
one; `EXPLAIN QUERY PLAN` for it: `SCAN e USING INDEX events_start` with a `CORRELATED SCALAR SUBQUERY` that is
`SEARCH s USING COVERING INDEX segments_camera_start (camera_id=?)`; the list plans are the two `SEARCH ... USING INDEX`
lines in section 8, open events `SCAN events USING INDEX events_open` (a partial index, so it reads only open rows). The
prune scans the table once per statement: at the 1,000,000-row ceiling that is a full index scan every five minutes, which is
acceptable for a background job but is not measured at that size (open risk 6). The real index crate uses `rusqlite`
(ADR 0005 section 4), possibly a different SQLite build; the implementing ticket re-runs the plan check there.

**M4. Facts read from the tree** (no command output worth quoting): `Cargo.lock` has `sha1 0.11.0` only; `tungstenite`,
`tokio-tungstenite`, `utf-8` and `data-encoding` are absent from the lock and from `~/.cargo/registry/src`; `axum-0.8.9`
`ws` feature and its `sha1 = "0.10"` requirement (above); `hyper-util 0.1.21` has `serve_connection_with_upgrades`;
`wardenlens-cli::wiring::http` uses `serve_connection` and `GracefulShutdown::watch`; `migrate.rs` lists migrations 1 to 4.

## Downstream tickets

Epic #17 is not planned yet; this table is the input for `/plan-epic #17`. Where a ticket and this ADR disagree, this ADR
wins (ADR 0004 convention). Each row's tests must include the TEST-9/P6 items named above.

| task (new ticket) | what this ADR fixes for it |
|---|---|
| core `events` module | types, `EndReason`, `Engine` with `EnginePolicy`, the section 4 rules and scenario table, the property test, the ports of section 2; catalogue `EventKind::Animal` (and its TOML parse test); `[events]` config keys with their bounds (section 11) in core's config |
| index: `events` migration and stores | the DDL and CHECKs of section 8, the exhaustive kind/source/reason code mapping, `EventStore` and `EventLister` implementations, keyset list, `recover_open`, `touch`, `next_id` from `sqlite_sequence`, the three prune rules, plan re-check on `rusqlite`; read-only open of an older index reports `NeedsMigration` as for migration 4 |
| events service crate | the task of section 6: order (broadcast, then store), 1024 queue, 250 ms tick, 30 s touch, 300 s prune, retry 3x, `Shutdown`, start-up `recover_open`, counters, `EventFeed`/`EventSubscribe` atomic snapshot |
| ONVIF PullPoint source | `SignalSource` for ONVIF per ADR 0002 section 4 (PT5S, host-only pull-point address check) and the mapping of section 7; no sleep between polls |
| Baichuan source (`wardenlens-baichuan`) | login plus MSG 31/33 per ADR 0002 section 2, written independently (no neolink code), the section 7 mapping with change detection; person/vehicle/animal marked unobserved until #78 |
| Dahua source (`wardenlens-dahua`) | CGI attach long-poll, digest auth, TCP keepalive and read-idle timeout (heartbeat not honoured), the section 7 mapping |
| API: `/events` and `/ws` | sections 9 and 12; `axum` `ws` feature (after the owner approves, Owner actions); accept loop uses `serve_connection_with_upgrades`; the WebSocket task observes shutdown; limits table; integration tests (16 sockets plus one stuck across graceful shutdown, lag to `resync`, revalidation close 4401, no credentials in the URL, `Origin` check for cookie auth once sessions exist) |
| cli wiring | construct sources per camera from the registry (ARCH-7: nothing per-site), start the service, `api.ws_max_connections`, config validation |
| R7 verification | the two-part acceptance test of section 10 |

## Consequences

- Easier: one tested state machine for every channel and for the Phase 3 GPU signals; deterministic tests (time is an
  input); adapters are thin and cannot disagree about timing; clients get live events and a consistent snapshot from one
  socket; storage and the feed are bounded by the registry (keys) and by constants, not by the device.
- Harder / accepted:
  - Two clocks in every input (wall and mono) and an engine that must be fed both; adapters must stamp both at read time.
  - A new crate (`wardenlens-events`), two new adapter crates and a new WebSocket dependency chain.
  - The accept loop changes (`serve_connection_with_upgrades`) and gains a class of long-lived connections that the
    graceful-shutdown path does not see by itself.
  - A truncated event is not a fact about the activity; the latch (rule 5) deliberately under-reports a very long continuous
    activity.
  - `updated_at` heartbeats mean a crash loses up to 30 s of end-time accuracy.
  - Events can outlive their video by up to five minutes (retention rule 1) and, for a camera with no segments, by 30 days.
  - Broadcast-before-store means a 404 for a just-announced id is possible for milliseconds.
  - The `SignalSource` name differs from the ticket's `EventSource`; the catalogue's `EventSource` stays the channel type.

## Open risks and follow-ups

1. **Camera-side latency is unmeasured** (section 10). R7 is claimed for the part Wardenlens controls; the per-driver live
   check in the adapter tickets decides whether a given camera meets it.
2. **Unobserved signals.** Baichuan AI types (#78), ONVIF `Changed` transitions, and the Tapo intrusion/line-cross/tamper
   topics were never triggered (ADR 0002 open risks 1 and 2). The mapping is documented, not verified; the adapter tests
   must use recorded fixtures only for what was observed and mark the rest.
3. **The 5 s hold is a default, not a measured optimum.** It should be tuned with real traffic; the table's S1 and the
   tick bounds hold for any value in 0 to 60 s.
4. **Latch vs long activity** (rule 5): a 40 minute continuous activity becomes one 10 minute truncated event. If that
   proves wrong in use, the alternative is "re-open on the next tick with a `continued_from` link" at the cost of a
   schema column and of phantom events when a `Stop` is lost; not decided here.
5. **No initial state after a reconnect on Dahua** (and possibly Baichuan): activity already in progress when the connection
   returns is missed until its next edge.
6. **Prune cost at the ceiling** is not measured at 1,000,000 rows (M3); the default cap is 100,000 and the job is
   bounded to 10 statements of 1,000 rows per run.
7. **The WebSocket dependency chain and its licence/advisory status are unmeasured** (M4, Owner actions).
8. **Event ids are only meaningful within a database**; restoring an old index backup reuses ids (the `sqlite_sequence`
   high-water mark goes back with it). Clients must key on the `epoch` and refetch on reconnect, as section 9 says.
9. **Time-of-check on `Origin`.** The allowed-origin list belongs to the UI-login ADR; until it exists, only header-token
   clients can use `/ws`, which is the safe default.

## Owner actions

None are needed to merge this ADR. Before the **API `/ws` ticket** can build, the owner must approve one new dependency
decision, because nothing was installed or downloaded here:

1. **Approve axum's `ws` feature** (adds `tokio-tungstenite` 0.29 and `tungstenite`, plus `sha1` 0.10 beside the workspace's
   0.11, and likely `utf-8`, `data-encoding`/`base64` pieces). The implementing agent runs `cargo fetch`/`cargo deny check`
   (it needs the crates.io index, so it cannot run in this offline spike), records the unique-crate delta and licences in
   its PR as ADR 0004 section 10 did for the others, and stops if a licence is not on the `deny.toml` allow list. The
   alternative, a hand-written RFC 6455 codec over hyper's upgrade, is rejected as a security-sensitive parser nobody
   needs to own (masking, fragmentation, length limits).
2. **No tool is needed for the gate**: this ADR adds no wasm, no `wasm-bindgen-cli` and no Chrome dependency. (Those
   belong to the UI ADR; nothing here constrains them.)
