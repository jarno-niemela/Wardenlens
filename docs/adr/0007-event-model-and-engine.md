# 0007. Event model, event engine and the event WebSocket

- Status: proposed
- Date: 2026-11-29
- Ticket: #273 (epic #17); amended by #390 and #408 (see "Review history")
- Amended by ADR 0017 (#813): sections 1, 4, 5, 8, 9 and 12 (a `motion` event carries a verdict; new engine inputs, columns, retention rule, socket and list fields; ADR 0017 sections 6 to 8).
- Amended by ADR 0022 (#948): section 7 (messages 600 and 696; person, vehicle and animal are emitted); ADR 0022 section 8.
- Amended by ADR 0020 (#876): section 9 (all API keys of one user are one principal; a change of a credential wakes the re-validation, about 2 s; events are filtered by the cameras of a key).
- Amended by ADR 0019 (#845): sections 1, 2 and 3 (source `analysis`, code 8; its `Lost` can wait up to 120 s while the hourly limit is used up; its signals carry the wall time of the frame; ADR 0019 section 3).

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

- UI login amends ADR 0004 section 9: sessions, Argon2id, admin/viewer roles, CSRF, throttling (the ruling's "optional
  in-process TLS" is **superseded by the TLS ruling below**); tokens keep working. **This ADR does not design that.** It
  requires only that the event WebSocket route authenticates through the same principal extractor as the REST routes,
  whatever credentials that extractor accepts (section 9).
- **TLS required off localhost (owner, 2026-11-29):** "HTTP only with TLS, do not allow plain unprotected HTTP connections on
  anything that leaves localhost", clarified as "if HTTP is used it must be with TLS outside localhost". Scope: HTTP and
  anything carried on HTTP, which includes **WebSocket upgrades**, is https/wss on every non-loopback listener; plain HTTP is
  allowed on loopback only. ADR 0009 makes TLS mandatory for the HTTP listener. Consequence here: the event socket is **`wss`
  on the TLS listener** and plain `ws` **on loopback only** (section 9).
- Vendor cloud accounts amend ADR 0002 section 4: any vendor cloud account the user opts into, with a generic
  vendor-account model and credentials in the vault. Nothing here depends on it: an event source is a channel (section 2)
  and a cloud-delivered event, if one is ever added, is one more channel value behind the same port.
- Live video: fMP4 over WebSocket for internet clients, and HTTP streaming on the local network (the ruling's words). This ADR
  decides only the **event** socket (`/api/v1/events/ws`, section 9). Live video gets its **own route, framing and limits in
  ADR 0008**; the event socket's limits (message size, close on a binary frame, connection cap) do not apply to it. Only the
  plumbing is shared: the `ws` dependency, `serve_connection_with_upgrades`, the permit hand-off and self-observed shutdown
  (section 9, "Plumbing").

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

Option 1, with the parameters below. The ticket's recommendation is followed except for four named deviations, each argued
where it occurs: the port is named `SignalSource` (section 2, a name clash); deadlines use the monotonic clock while stored
times use the wall clock (section 3); expired events are pruned by the events service's writer on its own timer instead of by
the storage tick (section 8); and the **row cap is per camera**, not global (section 8). The ticket's "publish on a bounded
broadcast" is kept, with the store decoupled from it by a write queue (section 6).

**Supported scale.** Every bound below is sized for the camera registry's own limit, `MAX_CAMERAS` = 1,024
(`wardenlens-index`, `cameras.rs`), so **8,192 keys** (`camera x kind`), not for the five-camera case. Where a number is
fine at 64 cameras and not at 1,024, the section says so.

### 1. What an event is

> Amended by ADR 0017 (#813): an event also has `verdict` and `filter_reason` (ADR 0017 section 6).
> Amended by ADR 0019 (#845): code 8 is the source `analysis` (ADR 0019 section 3).

An **event** is one contiguous period during which one camera reported one **kind** of activity, from at least one
**source** (channel).

| field | type | meaning |
|---|---|---|
| `id` | `EventId(u64)` | allocated by the engine (section 4); stored as `i64` with a checked conversion; not reused across restarts for stored events (section 5) |
| `camera` | `CameraId` | the registry id (ADR 0005 section 5 `cameras.id`) |
| `kind` | `EventKind` | one kind; two kinds on one camera at once are two events (no cross-kind merge, see below) |
| `sources` | set of `EventSource` | **every** source that was active at any time in the event (a union, never shrinks) |
| `started_at` | `UnixMs` | wall-clock arrival of the first `Active` signal that opened it |
| `ended_at` | `Option<UnixMs>` | `None` while open; wall-clock arrival of the last `Inactive` (reason `stopped`) or of the forced close |
| `end_reason` | `Option<EndReason>` | `None` while open; see below |
| `updated_at` | `UnixMs` | last time a write or the heartbeat touched the event, always `>= started_at` (crash recovery, section 5; clamping, section 3) |

**Open** means `ended_at` is `None`. **Closed** means it is set together with `end_reason`.

`EndReason` (stored code in parentheses; append-only):

| code | name | when | `truncated` |
|---|---|---|---|
| 1 | `stopped` | the last active source went inactive and the hold time passed | false |
| 2 | `max_duration` | the event was open for `events.max_open_secs` | true |
| 3 | `source_lost` | the last active source's connection dropped | true |
| 4 | `restart` | the service stopped (graceful) or the row was found open at start-up (crash) | true |
| 5 | `abandoned` | the orphan sweep found a row open in the store that the engine no longer has (section 6) | true |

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

The code is owned by **core**: `EventKind::event_code(self) -> Option<u8>` and `from_event_code(u8)` are exhaustive `match`es
in the crate that defines the enum (`#[non_exhaustive]` does not bind the defining crate, so a new variant fails to compile
there until it gets a code; `ClientDisconnect` returns `None`). The index crate only calls them; it cannot match
exhaustively on a `non_exhaustive` foreign enum. `CHECK (kind BETWEEN 1 AND 8)` is widened by a later migration, never by
editing this one. `EventKind::ALL` does not exist today: the core ticket adds it, with a table test over it (TEST-9) proving
`event_code`, `from_event_code`, `as_str` and the CHECK range agree.

**Sources.** The channel set is the catalogue's `EventSource` (`onvif`, `baichuan`, `cgi`, `analysis`). Stored as a bitmask:
`onvif` = 1, `baichuan` = 2, `cgi` = 4, `analysis` = 8 (the video analysis of this service, ADR 0019 section 3; a catalogue
entry cannot name it). The bitmask is `CHECK (sources BETWEEN 1 AND 15)`.

**No cross-kind merge.** A person event is not folded into the motion event that is open at the same time: the cameras
send them as separate signals with separate lifetimes (ADR 0002 section 4: Tapo `IsMotion` and `IsPeople` are
independent), and collapsing them would lose the person start time. The UI groups by overlap if it wants to. A kind with a
stronger meaning does not close a weaker one either.

### 2. Ports and where they live

All in `wardenlens-core`, module `events` (pure, no I/O, no tokio; ARCH-1). Names that collide with existing core names
are module-qualified and not re-exported under their bare name at the crate root (`connection::Event` exists).

> Amended by ADR 0019 (#845): the `Lost` of the source `analysis` can wait up to 120 s while its hourly limit is used up, with its true time (ADR 0019 section 3).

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
pub trait EventStore {            // writes; implemented in wardenlens-cli over the synchronous index (below)
    type Error: std::error::Error;
    fn apply(&self, t: &Transition) -> impl Future<Output = Result<(), Self::Error>> + Send;   // monotonic upsert (section 8)
    fn touch(&self, ids: &[EventId], at: UnixMs) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn recover_open(&self, now: UnixMs) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn sweep_orphans(&self, keep: &[EventId], now: UnixMs) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn next_id(&self) -> impl Future<Output = Result<EventId, Self::Error>> + Send;
    fn prune(&self, policy: &PrunePolicy, now: UnixMs) -> impl Future<Output = Result<PruneReport, Self::Error>> + Send;
}
pub trait EventLister {           // reads; implemented in wardenlens-cli over the synchronous index, consumed by api
    fn list(&self, f: &EventFilter, limit: EventLimit, cursor: Option<&EventCursor>)   // EventLimit: 1 to 1,000, checked when built, never clamped
        -> impl Future<Output = Result<EventPage, EventListError>> + Send;
    fn get(&self, id: EventId) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send;
}
pub trait EventFeed {             // one subscriber's view of the live transitions; implemented by wardenlens-events
    fn recv(&mut self) -> impl Future<Output = Result<Transition, FeedError>> + Send;   // FeedError::{Lagged(n), Closed}
}
pub trait EventSubscribe { type Feed: EventFeed + Send; fn subscribe(&self) -> Subscription<Self::Feed>; }   // sync, no await
pub struct Subscription<F> { pub feed: F, pub seq: u64, pub open: Arc<[Arc<Event>]> }   // open set and seq are consistent with feed; a clean subscribe is an Arc clone
```

The error types follow ADR 0005's `SegmentListError` pattern (no row data in the text, SEC-6); the implementing ticket
adds a test per variant (P6). Core cannot name `tokio::sync::broadcast`, hence the `EventFeed` trait: the tokio type is
wrapped in the events crate and `api` only sees the trait, so handlers and the WebSocket task are testable with a fake
feed (ADR 0004 section 8, ARCH-3).

`EventSubscribe::subscribe` is a **synchronous** call that returns the receiver, the open-event snapshot and its `seq`
together under one `std::sync::Mutex`, the **open-set mutex**. The engine task holds that mutex **for the whole step**:
every `seq` assignment, open-set update, broadcast and write-queue `submit` of the step's transitions happen inside one
acquisition, and there is no `.await` while it is held (section 6). A subscriber therefore sees the state **before** a step or
**after** it, never between two of its transitions, so a snapshot never misses a transition or repeats one (W13; section 9).
(Amendment #390: the round-5 text swapped the snapshot once per step but took the lock once per transition, so a subscriber
that locked between two transitions of one step got a `seq` ahead of its snapshot; example: a step closes id 5 and opens the
deferred id 6, and the client's open set ended as {5, 6} while the engine's was {6}.)

**The snapshot is rebuilt lazily, not per step.** The open set is a map `EventId -> Arc<Event>`; a transition updates one entry
(O(log keys) and one small allocation) and sets a **dirty flag**. **`subscribe` rebuilds the `Arc<[Arc<Event>]>` snapshot
only if the flag is set**, clears it and returns a clone of the `Arc`; the rebuild copies pointers and never deep-copies an
event. Cost per input, restated (M6, 8,192 open events): **the engine's snapshot work is the map update and a flag, about
0.13 microseconds per input** (the round-5 per-step rebuild of a deep-cloned `Arc<[Event]>` was **540 microseconds per
step**, about 4,000 times more, and cost 85 percent of a core at the worst-case change rate); a `subscribe` with nothing changed
is an `Arc` clone (0.04 microseconds), and one after a change rebuilds in about **120 microseconds** (p99 158), held under
the mutex, so the engine waits at most that long, once per subscribing socket, never per input. The WebSocket task serialises from
its `Arc` outside the lock.

**Worst cases (estimates, unmeasured except where M6 says; the implementing ticket measures the first two).**
- **Resync at the connection cap.** At 64 sockets (the largest `api.event_ws_max_connections`) all resyncing at once is at most
  64 rebuilds, each at most about 120 microseconds: **about 7.7 ms of mutex time in all**, spread over the sockets (the engine
  waits at most one rebuild, 120 microseconds, at a time), and fewer in practice because a second `subscribe` that finds the
  flag clear is an `Arc` clone. The caps bound it.
- **A large realistic step.** A `Shutdown`, or a `max_open` expiry that lands on many keys together, with 8,192 events open is
  8,192 `Closed` transitions in one step: about 8,192 x (0.13 microseconds of bookkeeping plus a broadcast send and a write
  queue submit, estimated at 0.3 to 1 microsecond each) = **about 3 to 10 ms of hold**. It is **more than the broadcast
  capacity of 4,096, so every subscriber lags and resyncs once** (a resync storm of up to 64 sockets, each followed by a
  snapshot of whatever is open then, which after such a step is nearly empty); the engine, the write queue and REST are
  unaffected (section 9 "Lag").
- **The pathological step** of section 4 (65,544 transitions, every key with four pending opens and four tokens back at once):
  the same per-transition estimate (0.13 microseconds of bookkeeping plus 0.3 to 1 microsecond of broadcast and submit, 0.43 to 1.13 in
  all) gives **65,544 x 0.43 to 1.13 = about 28 to 74 ms of hold**; subscribers and the sweep wait for it and the broadcast lags.
  The events service ticket measures that hold and a `subscribe` issued inside such a step (downstream row).
- **`subscribe` blocks a tokio worker.** It is a **synchronous** `std::sync::Mutex` lock on whatever worker runs the WebSocket
  task, so it blocks that worker for the wait (a step's hold, or one rebuild: microseconds normally, the estimates above in the
  worst cases). That is accepted at these sizes; **the implementing ticket measures the p99 wait of `subscribe` under a
  64-socket resync storm and, if it exceeds 1 ms, wraps the call in `tokio::task::block_in_place`** (multi-thread runtime) or
  hands the subscription to a dedicated thread. The engine task is not on that path.

**Crates.** `core` gets module `events` (types, the engine, the ports). The adapters are new or existing I/O crates, each
created by the ticket that needs it (ADR 0004 section 8): ONVIF PullPoint in the existing `wardenlens-onvif`; Reolink
Baichuan in a new `wardenlens-baichuan`; Dahua CGI in a new `wardenlens-dahua`; the orchestrating service (section 6) in
a new **`wardenlens-events`** crate (depends on `core` only, tokio `rt`, `sync`, `time`). **`wardenlens-index` is
synchronous (no tokio) and gets plain synchronous event methods**; the async `EventStore` and `EventLister` ports are
implemented in `wardenlens-cli` by `SharedIndex`, which runs each call in `spawn_blocking` around the one `Mutex<Index>`
shared with the recorders and the storage task (section 6). `api` consumes `EventLister` and `EventSubscribe` by generics;
`cli` wires them. This amends ADR 0004 section 8's crate map by reference (rows added, direction rules unchanged: adapters do
not depend on each other).

### 3. Time base

> Amended by ADR 0019 (#845): signals of the source `analysis` carry the wall time of the frame they speak of, not of the decision (ADR 0019 section 3).

- **Stored times are wall-clock arrival, UTC Unix milliseconds, as `UnixMs`** (2000-01-01 to 2099-12-31, the bounds of the
  `segments` CHECKs). Camera times (`timeStamp`, `UtcTime`; Dahua parts have none) are discarded. This matches ADR 0002
  section 1 and ADR 0005 section 2, so an event's interval can be joined to `segments` without translation.
- **Deadlines use the monotonic clock** (`MonoMs`): the hold time, the maximum open duration and the rate-limit refill are
  computed from `Arrival::mono`. This is the first deviation from the ticket text ("`now` as input"): every engine input
  carries **both** values. A forward wall step (NTP at first sync, ADR 0005 section 2 clock rules) would otherwise fire every
  hold at once, and a backward one would freeze them (scenarios S5, S5b).
- **Arrival is stamped by the driver, immediately after the read that completed the message** and before parsing or any
  other `.await`, from the `Clock` and `MonotonicClock` ports. The engine never reads a clock.
- **The engine's own clock is the largest mono it has seen.** `m = max(input.mono, last_m)`; an input whose mono is earlier
  than the last processed one (a signal queued behind a later tick) is treated as arriving at `last_m` (S8, S8b). All mono
  arithmetic saturates (`saturating_add`, `saturating_sub`); no input can make it panic or wrap (S9, ERR-1).
- **Every input first expires the deadlines at or before `m`, then is applied, then expires again** (the second pass is
  what makes `hold = 0` close at once and lets a deferred open fire). Hence a rule's result never depends on **when the
  `Tick` happened to run**: the periodic `Tick` only guarantees that a deadline with no later input still fires within one
  tick; it is not part of any rule (tick-phase independence, S1b and the phase table below). Deadlines are inclusive: an
  input at exactly the hold deadline sees the event already closed. **Every deadline popped by that first pass (hold,
  `max_open` and token) is evaluated at its own instant, in deadline order, before the input that follows it**, never at the
  later instant the pass happened to run; in particular a token is taken at the time it became due, which is what keeps the
  rate-limit bucket independent of tick phase and of long gaps (rule 7, A1, R1, G1, B1).
- **Stored end times do not depend on the processing instant.** A hold closes at the wall time of the stop that started it;
  a `max_duration` close ends at `started_at + max_open`; a `source_lost` close ends at the wall time of the `Lost` input;
  `Shutdown` at its own wall time.
- **Clamping.** `ended_at = max(end, started_at)`, then `min(that, started_at + 3,600,000 ms)`, then `min(that, the largest
  UnixMs)` (4,102,444,799,999, the end of 2099): **end times saturate, they never overflow or fail `UnixMs::new`** (ERR-1;
  S15). `updated_at` saturates the same way. The first bound keeps
  `ended >= started` after a backward wall step; the second keeps the stored duration within the CHECK after a forward step
  of hours. The stored duration of an event across a step is wrong by design and bounded; the monotonic deadline still
  closed it on time. `updated_at = max(at.wall, started_at)` wherever it is written (section 6), so a backward step cannot
  violate `updated_at >= started_at` (S5b is the engine side, W5 the store side).
- A wall time outside the year-2000 to 2099 range makes the signal unconstructable (`UnixMs::new` fails): the driver drops
  it and counts it, the same hold-off as ADR 0005 section 2.
- Events and recordings correlate by wall time only. A segment that starts at or before an event's `started_at` and ends
  after it contains the picture; no pre-roll is stored in the event (clips read earlier video from the recordings).

### 4. The engine (pure state machine)

> Amended by ADR 0017 (#813): two more inputs, `Analysis` and `Judged`, with their timers; without them nothing changes (ADR 0017 section 6).

```rust
pub struct Engine { /* policy + per-(camera, kind) state; no clock, no I/O */ }
pub enum EngineInput { Signal(RawSignal), Lost { camera, source, at }, Tick(Arrival), Shutdown(Arrival) }
impl Engine {
    pub fn new(policy: EnginePolicy, first_id: EventId) -> Self;
    pub fn step(&mut self, input: EngineInput, out: &mut Vec<Transition>);   // at most 8 x keys + 8 transitions (section 4); never blocks
}
pub struct Transition { pub seq: u64, pub change: Change /* Opened|Updated|Closed */, pub event: Event }
```

`Transition` carries the **whole event** (self-contained for the store, the WebSocket and the tests). `seq` is a `u64`
counter from 1, reset at each process start. Within one step, transitions are produced in deadline order, `(deadline, camera, kind, type)` (section 4), so output
is deterministic.

**Policy (defaults and bounds; config keys in section 11).**

| parameter | default | bounds | meaning |
|---|---|---|---|
| `hold` | 5 s | 0 to 60 s | after the last active source of a key goes inactive, wait this long before closing; an `Active` of any source of that key before the deadline cancels it (flap merge). **0 means no merging at all** (S7) |
| `max_open` | 600 s | **60 s** to 3,600 s | an event open this long on the monotonic clock is closed (rule 4). The minimum exceeds the longest wait of a pending open (4 entries x 10 s = 40 s), so a deferred event is never already past its maximum when it opens |
| tick | 250 ms | constant | the service sends a `Tick`; a deadline with no other input fires at most one tick late |
| open bucket | burst 10, one token per 10 s | constants | **per (camera, kind)**, so 360 opens per hour sustained; rule 7 |

Why 5 s: ADR 0002 section 2 measured Baichuan `MD` to `none` at 2 to 12 s with one push per transition, so activity that
pauses for a moment produces a short `none` gap; Tapo toggles `IsMotion` on its own cadence (277 `Motion` lines in three
short watches). Five seconds merges the common stutter without making the end of an event feel late; it is a default, not a
measured optimum (open risk 3).

State is per key `(camera, kind)`: `active` (sources currently `Active` and not latched), `latched` (sources, rule 5), the
open event if any (id, `seen` = the stored `sources` union, `started` wall and mono, an optional hold deadline with the wall
time of the stop that started it), up to **4 pending opens** (rule 7) and the bucket. Keys number at most `cameras x 8`
(8,192 at `MAX_CAMERAS`), so the state is bounded by the registry, not by the device.

**Cost and the deadline index.** The engine does **not** scan the keys per input. It keeps a `BTreeMap` of deadlines keyed
`(deadline mono, camera, kind, type)` with `type` one of `Hold`, `Max`, `Token` (in that order), holding each key's hold
deadline, `max_open` deadline and next-token time (the instant its bucket next has a token, for a key with a pending open).
**The type is part of the key**: two deadlines of one key that coincide (S3d) are two entries, and neither overwrites the
other, so a stuck event is still closed and latched. (Earlier drafts keyed by `(deadline, camera, kind)`, where coinciding
deadlines overwrote each other.) *Implementation note (#311):* the core engine keeps **one** entry per key, at the key's
earliest deadline, and names the type from the key's own state when the entry is popped (`Hold` before `Max` before `Token`
on a tie); after each handled deadline the entry is recomputed, so the second of two coinciding deadlines is reached in the
same expiry pass and nothing can be overwritten. The observable order, `(deadline, camera, kind)`, is the same. A second
ordered map of keys by `(camera, kind)` lets `Lost` reach the 8 keys of a camera by
a range query. Expiry pops the entries at or before `m`: O(log keys) per input plus O(log keys) per expired deadline;
`Shutdown` is O(keys). A linear scan per input is O(keys) = 8,192 and is **not** acceptable. Transitions inside one step are
produced in `(deadline, camera, kind, type)` order (the prototype in the appendix scans keys in `(camera, kind)` order for
clarity and compares **normalised, sorted** output, so the order is not part of what it checks).

**Step bound.** One step emits at most **8 transitions per key plus 8**: each key has at most 4 pending opens, each of which
can emit an `Opened` and a `Closed`, and a step that expires a deadline for a key can also close its event (which then
cannot have pending entries, so the two do not add). At `MAX_CAMERAS` that is 65,544 transitions in the worst, contrived
step (every key with 4 pending opens and 4 tokens back at once, A4); a realistic step emits a handful. The sizes that depend
on it are in section 6 and 9. With the verdict inputs of ADR 0017 a `motion` key can emit 22 more: one verdict change for each of
its 14 kept events, the open one and the 4 pending opens, and 3 for the event that follows a filtered one at `max_open`.

**Rules** (each is a scenario in the table below; the implementing ticket takes the table as its test list).

1. **`Active` from source s.** If s is latched: ignore it. Otherwise add s to `active`.
   - Event open, in its hold or not: cancel the hold; if s is not in `seen`, add it and emit `Updated`, else emit nothing (a
     repeated `Active` is free, so a flapping device cannot flood the feed). A reconnect that re-emits the level inside the
     hold therefore re-joins the same event and costs no token (S12).
   - No event open: open one **at once**, with no start delay (R7 holds by construction, section 10), if the bucket has a
     token (rule 7); emit `Opened`.
2. **`Inactive` from s.** If s is latched: clear its latch and nothing else. Otherwise remove s from `active`; if `active` is
   now empty and an event is open and not already holding, start the hold: deadline `m + hold`, remember the wall time.
   `Inactive` with nothing open is ignored (ONVIF `Initialized` with `IsMotion=false` is exactly this, S6).
3. **`Pulse`** is `Active` followed by `Inactive` at the same arrival (vendor signals with no end). It opens, holds for
   `hold`, closes as `stopped`.
4. **Expiry** (runs before and after every input, for each key). With a hold in progress, if the hold deadline **or** the
   `max_open` deadline (`started.mono + max_open`) is at or before `m`: close as **`stopped`** at the wall time of the stop,
   **no latch** (the activity had ended; a later real `Active` must open a new event, S3b). With no hold in progress and the
   `max_open` deadline reached: close as `max_duration` with `ended_at = started_at + max_open`, and **latch the sources that
   are still active** (rule 5); `active` becomes empty.
5. **Latch, per `(camera, kind, source)`.** A source still `Active` at a `max_duration` close is latched: its further `Active`
   signals are ignored (so a stuck level yields one truncated event, not one every ten minutes) until that source sends
   `Inactive` or is lost. A latch never affects another source: an edge from a different source of the same key opens
   or joins an event normally (S3). Latches are visible: each is logged once at `warn` and counted in the health gauge
   `events_latched` with `(camera, kind, source)` in the health report, so a silent source is not invisible. A genuinely
   continuous activity longer than `max_open` is reported as its first `max_open` (open risk 4). A **filtered** event does
   not latch: its active sources go on in a new event (ADR 0017 section 6).
6. **`Lost` from source s on camera c.** For every key of c: clear s from `latched`. If an event of that key is **in its
   hold**, do nothing (the hold completes as `stopped` at the stop's wall time, S4c). Otherwise remove s from `active`, and
   if `active` is now empty and an event is open, close it **at once** as `source_lost` with `ended_at` = the wall time of
   the `Lost` input (S4). A key with another source still active keeps its event (S4b). If instead the key has a **pending
   open** whose source goes away (no stop recorded yet), the pending entry records the `Lost` as its stop and is marked
   `lost`: when it opens it is closed at once as **`source_lost`** (truncated) at the `Lost` wall time (A3); a pending entry
   that already has a recorded stop is in its hold, so `Lost` is a no-op there too (A3b). `Connected` needs no engine step;
   the drivers' own change-detection state is reset at both `Lost` and `Connected` (section 7).
7. **Open rate limit, per `(camera, kind)`.** Opening an event takes a token. The bucket has a burst of 10 and **anchored
   token times**: token k after the anchor arrives at `anchor + k x 10 s` of monotonic time. A take happens at a
   deterministic instant, the input's mono for a direct open and **the token's own due instant for a deferred one** (section
   3), and refills lazily to that instant: whole tokens are added and the anchor advances by exactly the tokens added; if
   that fills the bucket, the clock **restarts at the take** (the anchor becomes that instant), so an idle bucket earns no
   credit beyond its burst (B1) and a long engine gap loses no token (G1). Because every take is at its own instant, the
   bucket never depends on when expiry ran (R1). A kind's bucket is independent of the other kinds', so a busy `motion` cannot
   starve `person` (S10). With no token the `Active` is **not dropped**: the source enters `active` and a **pending open** is
   recorded for the key. A pending open keeps the **original arrival, wall and mono**: its `started_at` is the wall time of
   that `Active`, and when it opens, its `max_open` deadline counts from that **mono**, not from the instant a token
   arrived, so the result does not depend on when the expiry pass ran (A1). It also records the stop (wall and mono) if the
   source goes inactive before a token is available.
   - **Which activity an `Active` belongs to.** While pending entries exist and no event is open, an `Active` joins the newest
     entry only if that entry has no recorded stop (same activity), or its stop is **less than `hold` before** the `Active`
     **and was not a `Lost`** (a flap, A2b; a lost stop is final, as in the prototype). With `hold = 0` that is never true, so activities never merge (A2). Otherwise it is a **new activity** and
     gets **its own pending entry**.
   - **Queue bound.** At most **4 pending entries per key**. When the queue is full, a further new activity is **coalesced**
     into the newest entry (its stop is cleared; one event then spans both) and counted (`events_coalesced_opens`). Those
     numbers are counted, not hidden: coalescing happens only when the bucket is empty and four activities of one kind on
     one camera are already waiting, i.e. a flood.
   - **Draining.** Each token opens the oldest entry (original start; if it has a recorded stop, the event opens already in
     its hold, whose deadline counts from the **stop's mono**, so if that has passed it closes at once as `stopped` at the
     stop's wall time; if it was `lost`, it closes at once as `source_lost`). Entries drain in order.
   Pending opens are counted (`events_pending_opens`). Only a **new** event costs a token; joining an open or holding one
   does not. This bounds what a hostile camera can put into the database to 360 events/hour per (camera, kind), on top of the
   per-camera row cap (section 8).
8. **`Shutdown`.** Close every open event as `restart` with `ended_at` = the input's wall time; discard pending opens
   (counted).
9. **Rejected input.** `ClientDisconnect` as a kind, a camera the service has no source for, and an out-of-range wall time
   are rejected by the service or driver before the engine and counted; the engine itself treats an unknown input as a
   no-op (no panics, ERR-1).

**Scenario table.** `T0` = 1,700,000,000,000 (a valid `UnixMs`); `wall = T0 + mono` unless a wall offset is given; `hold` = 5 s,
`max_open` = 600 s unless stated; times are ms offsets. "Normalised" = ignoring ids, with a final tick far enough past the
last input. The prototype in the appendix asserts every engine row; the `W` rows are for the service tests.

| id | input sequence | expected |
|---|---|---|
| S1 flap | A active 0; A inactive 1,000; A active 3,000; A inactive 4,000 | one event, `Opened` at 0, `Closed` `ended_at = T0+4,000` `stopped` |
| S1b hold boundary | A active 0; A inactive 4,000; A active 8,999; A inactive 9,000; A active 14,000 | 8,999 merges (deadline 9,000 not reached); the stop at 9,000 has deadline 14,000, so the `Active` at exactly 14,000 sees the event closed (`ended_at = T0+9,000`) and opens a second event; **the same with no tick at all and with ticks every 1, 7, 250 or 997 ms** |
| S2 two sources | A active 0; B active 1,000; A inactive 2,000; B inactive 61,000 | `Opened{A}`, `Updated{A,B}`, no close while B is active, `Closed{A,B}` `ended_at = T0+61,000` |
| S3 per-source latch | A active 0; mono 600,000; B active 700,000; A active 710,000; A inactive 720,000; A active 730,000 | `Closed` `max_duration` `ended_at = T0+600,000` with A latched; B opens a new event `{B}` (the latch is A's only); A's `Active` at 710,000 is ignored; the latch clears at 720,000; A at 730,000 joins: `Updated{A,B}` |
| S3b max during hold | A active 0; A inactive 598,000; A active 602,000 | max deadline (600,000) passes during the hold: `Closed` `stopped` `ended_at = T0+598,000`, **no latch**; the `Active` at 602,000 opens a second event |
| S3c latch holds | A active 0; A active 610,000 (after the max close) | one `Opened`, one `Closed` `max_duration`; the second `Active` opens nothing |
| S4 lost | A active 0; `Lost` A 2,000 | `Closed` `source_lost` `ended_at = T0+2,000` |
| S4b lost, other source | A and B active 0; `Lost` A 2,000 | event stays open |
| S4c lost in hold | A active 0; A inactive 1,000; `Lost` A 2,000 | nothing at 2,000; `Closed` `stopped` `ended_at = T0+1,000` (not `source_lost`) |
| S5 forward wall step | A active 0; A inactive at wall T0+7,200,000, mono 10,000 | `Closed` `stopped` `ended_at = T0+3,600,000` (clamped), closed on the monotonic deadline |
| S5b backward wall step | A active at wall T0+5,000 / mono 5,000; A inactive at wall T0+1,000 / mono 6,000 | `Closed` `ended_at = T0+5,000` (`ended = started`, never before) |
| S6 stray stop | A inactive with nothing open | nothing |
| S7 hold 0 | hold 0; A active 0; A inactive 1,000; A active 1,000; A inactive 1,001; A active 1,002 | three events; no merging, whatever the tick period |
| S8 late input | A active 0; A inactive 1,000; tick 7,000; A active with mono 3,000 | the stale mono counts as 7,000: the first event is `Closed` at 1,000, the late `Active` opens a second one |
| S8b late stop | A active 0; tick 7,000; A inactive with mono 3,000 | the hold starts at 7,000 (deadline 12,000, not 8,000): still open at tick 9,000, `Closed` `stopped` at 12,000 |
| S15 end-time saturation | A active at wall = the largest `UnixMs` minus 1,000; `max_open` fires | `Closed` `max_duration` with `ended_at` = the largest `UnixMs` (not past it), no panic, no overflow |
| S9 saturation | A active at mono `u64::MAX - 5`; inactive at `MAX - 4`; tick at `MAX` | closes `stopped`, no panic or wrap |
| S10 per-kind bucket | hold 0; 11 `motion` open/close pairs 100 ms apart; `person` active 1,500 | 10 `motion` events open at once; the 11th `Active` is **deferred, not dropped**; `person` opens immediately (own bucket) |
| S13 deferred open | S10 up to mono 9,999, then a tick at 10,000 | 10 motion opens at 9,999; at 10,000 the 11th is `Opened` with its **original** `started_at` (`T0+1,000`) and, its stop having been recorded, `Closed` `stopped` at `T0+1,050` |
| S12 reconnect | A active 0; A inactive 1,000; `Lost` A 1,500; `Connected`; A active 2,000; A inactive 3,000 | one event, same id, no second `Opened`, no token taken; `Closed` at `T0+3,000` |
| S14 shutdown | A active 0; `Shutdown` at 500 | `Closed` `restart` `ended_at = T0+500` |
| A1 deferred open | ten `motion` open/close pairs 100 ms apart (hold 0) empty the bucket; A active 1,000 and stays active; token back at 10,000 | the 11th `Opened` has `started_at = T0+1,000` whatever the tick phase, and its `max_open` runs from mono 1,000: `Closed` `max_duration` `ended_at = T0+601,000` (not 610,000) |
| A2 hold 0, queued activities | the ten pairs; A active 1,000; inactive 1,050; active 1,100; inactive 1,150 (hold 0) | two pending entries, two events: starts `T0+1,000` and `T0+1,100`, ends 1,050 and 1,150 `stopped`, opened by successive tokens (10,000 and 20,000); **never merged** |
| A2b pending flap | burst 1, hold 5 s; A active 0, inactive 1,000 (opens, closes `stopped` at 1,000); active 7,000 (pending); inactive 7,500; active 9,000; inactive 9,500; active 15,000; inactive 15,500 | 9,000 is within the hold of the stop at 7,500: one event `T0+7,000` to `T0+9,500`; 15,000 is more than a hold after 9,500: a third event `T0+15,000` to `T0+15,500` |
| A3 lost on pending | the ten pairs; A active 1,000; `Lost` A 2,000 | when a token returns: `Opened` `T0+1,000`, `Closed` `source_lost` `ended_at = T0+2,000` |
| A3b lost in a pending hold | the ten pairs; A active 1,000; inactive 1,050; `Lost` A 2,000 | `Lost` is a no-op: `Closed` `stopped` `ended_at = T0+1,050` |
| A4 step bound | 26 cameras x 8 kinds, burst 4, each key with 4 events done and 4 pending entries (hold 0); a tick with all 4 tokens back | one step emits exactly 8 x keys transitions (1,664 for 208 keys), within the bound of 8 x keys + 8 |
| S3d coinciding deadlines | A active 0; A inactive 595,000 (hold deadline 600,000 = the `max_open` deadline); A active 601,000 | both deadlines of the key fire: `Closed` `stopped` `ended_at = T0+595,000`, no latch; the `Active` at 601,000 opens a second event |
| R1 bucket phase | burst 1, hold 1 s, `max_open` 30 s (below the configured minimum on purpose: the engine takes any value); A active 21,567, inactive 25,734; B active 29,494, inactive 29,816; A active 37,230; B active 44,529 | identical normalised output at every tick phase (the round-3 engine differed at a tick period of 1 ms) |
| G1 long gap | burst 3, hold 0; three quick events, a fourth deferred (drained at its token time 10,000); 100 s of silence; three more events at 100,300 / 100,400 / 100,500 | all three late events open at once (7 opened by 100,600): the gap lost no token |
| B1 idle credit | burst 2, hold 0; events at 60,000 / 60,100 / 60,200 after a 60 s idle | exactly 2 opened at once, the third when its token is due |
| F fuzz | 3,000 seeded random sequences: bursts 1 to 10, hold 0/1/5 s, `max_open` 30/60/600 s, 2 cameras, 2 kinds, 2 sources, gaps up to 150 s, `Lost` included; ticks every 7, 250, 997, 3,001 and 150,000 ms, each at two phases | the normalised output equals the no-tick run for all 30,000 runs; and per key: at most one open event, no overlap, `ended >= started`, `ended - started <= max_open`, sources never shrink, every `Opened` gets a `Closed` |
| P phase table | S1, S1b, S2, S3, S3b, S3c, S3d, S4, S4b, S4c, S5, S5b, S6, S7, S10/S13, S12, A1, A2, A2b, A3, A3b, R1, G1, B1, S15 | **identical normalised output with no ticks and with a tick every 1, 7, 250 and 997 ms** (S8, S8b depend on input order by definition and are excluded) |
| W1 stalling store | `apply` never returns, and the token store shares the stalled lock (as `SharedIndex` does today; **form A**); **the stall starts right after a successful re-validation of each socket** | WebSocket frame for an `Active` arrives < 500 ms; the intake queue stays empty; `Tick` fires on time; **the same holds for 120 s, past three re-validation periods**: **per socket, relative to its own last successful check `L`, the socket closes with 1011 (never 4401) between `L + 90 s` and `L + 95 s`** (about 60 to 95 s after the stall), and frames keep arriving until then; **outstanding blocking lookups never exceed the 16 lookup permits, over the whole 120 s, including after the sockets have closed with 1011** (amendment #490: re-validation lookups take the **authenticated share** of those 16, so the bound is 16, not 16 plus the sockets; the re-validation lookups of the sockets and the flood of attempts all count against the same 16) (an **instrumented outstanding-lookup count** is asserted, not the runtime's thread count, with 16 sockets and a flood of upgrade and REST attempts during the stall: each attempt takes a permit with `acquire` inside its 2 s deadline, so the first 16 start a blocking lookup and every other attempt **waits, and answers `503` with `Retry-After: 5` when its 2 s deadline passes**; **before the stall, a healthy lookup that waits 126 ms behind a held lock still succeeds** (no early `503`); the permit is released only when the blocking call returns, which the test checks by releasing the stall and seeing the count fall to 0; a socket is never held open until its lookup returns). **Form B (ADR 0009 section 7, the snapshot is the credential source):** the test **stalls the snapshot refresher explicitly** (its store reads block; a stalled index lock alone does not stall a form-B refresher that has its own reader, **unless ADR 0009's shared-lock fallback is in use, in which case the index stall alone suffices**), the re-validation reads the snapshot and the sockets stay open for the whole 120 s (the snapshot is stale, not too stale); 1011 follows only once the snapshot is too stale (300 s after its last refresh) and then **within 90 s of that mark** (the first failed period within 30 s, the third 60 s later; a snapshot read fails at once, so there is no 5 s timeout in form B) |
| W2 failing store | `apply` returns an error, and the token store errors too | same; every `Closed` is retried with backoff until the store recovers, then all rows converge; **a re-validation error or timeout never closes a socket before the third failed period**, and a store that recovers after one or two failed periods leaves the socket open (form A; in form B a store error does not fail a period until the snapshot is too stale) |
| W2b definite revoke | the token is revoked (or the session ends) while the store is healthy | the socket closes with **4401** within one period (30 s) and, in form B, one refresher reload (normally under 2 s: ADR 0009 section 7 rule 1) and the client shows a login prompt; with a stalled store (form A) the same revoke is not seen until the store answers, and the socket stays open meanwhile, at most until the 1011 at `L + 95 s`; **in form B with the refresher stalled the revoke takes up to 300 s for new requests and up to about 390 s for an open socket, which closes with 1011 and not 4401** (300 s until the snapshot is too stale, then at most 90 s for the three failed periods; ADR 0009 section 7 rule 4, accepted there as its open risk 7) |
| W13 mid-step subscribe | a step emits several transitions (appendix B: hold 0, `max_open` 5,000, burst 1; a tick at 12,000 closes motion by `max_open`, opens the deferred person and closes it again), and a subscriber tries to take the lock before each transition and after the last | with the whole-step lock none is served inside the step (each blocks until it ends); **every subscriber's snapshot plus the events with a larger `seq` equals the engine's open set**, under every tick schedule (none, 1, 7, 250, 997 ms) for the 25 phase-independent scenarios and for the 3,000 fuzz sequences; every snapshot also equals the log folded to its own `seq`, and each subscriber is re-checked after every later step; the round-5 design (per-transition lock, per-step swap), a lazy snapshot whose dirty flag is never set, and one whose flag is not set by an `Updated` (source B joins motion at 3 ms) all fail it (appendix B) |
| W3 queue coalescing | writer stalled; one id gets `Opened`, 100 `Updated`, `Closed` | one queued entry (the `Closed`), FIFO position of the first; overflow counter 0 |
| W4 queue overflow | writer stalled; 10,000 distinct ids `Opened` | `Opened`/`Updated` of ids beyond the 8,192 soft limit are dropped and counted; their later `Closed` is accepted and upserts the row |
| W5 backward step in store | event `started_at` T0+50,000; touch at wall T0+10,000 | `updated_at = T0+50,000` (SQL `MAX`); no CHECK failure; row can still be closed |
| W6 monotonic upsert | row closed; then a stale `Updated`, then a second `Closed` with a later time, then `Closed` over an `abandoned` row | the row keeps its first close; each stale write is a no-op (`WHERE ended_at_ms IS NULL`) |
| W7 orphan sweep | row open in the DB, absent from the engine and from the queue, `updated_at` older than 90 s | closed as `abandoned` at `min(updated_at, started+3.6M)`; a row whose `Closed` is still queued is **not** swept |
| W8 flooding camera | camera X writes 500 closed rows, camera Y 5, cap 100 | X keeps its newest 100, Y keeps 5 |
| W9 backstop (owner: the index ticket) | 1,050,000 rows over 1,024 cameras, one with 20,000 | one run, counts read once, largest cameras lowered first, each statement 250 rows, every camera ends at or under the level the plan gave it, total at most 1,000,000; `event_counts` equals `GROUP BY` afterwards |
| W10 batching (owner: the events service ticket) | 5,120 applies queued | applied in batches of 256 (one commit each); throughput at least the 819/s flood rate in the store test with `synchronous=FULL` |
| W11 stuck head (owner: the events service ticket) | `apply` fails (transient) for 30 s or 10 attempts | `events_store_stuck` health error raised and kept raised; cleared when the head applies or is dropped |
| W12 start-up (owner: the events service ticket) | `recover_open` or `next_id` fails, then succeeds | no event is served (503) until both succeed; no id is guessed; after 10 failed attempts or 30 s a health error `events_startup_blocked` is raised |

Further tests the implementing ticket must add (TEST-6/8/9): two sources stopping at the same mono; a property test (TEST-9)
that (the prototype's fuzz row F is a first version of it) for any signal and tick sequence there is at most one open event per key, `ended >= started`, `seq` strictly increases,
`sources` never shrinks, the normalised output is independent of the tick schedule, and every `Opened` gets exactly one
`Closed` once inputs stop and a tick passes `max_open`; and a mutation check of each guard (the appendix lists the mutants
the prototype's scenarios kill).

### 5. Crash and restart

> Amended by ADR 0017 (#813): recovery also sets pending rows, open filtered rows and filtered rows that closed just before a crash to `none` (ADR 0017 section 6).

The row exists from `Opened` (option 4 rejected). The writer (section 6) refreshes `updated_at` of the open events every
**30 s** (`touch`, at most `cameras x 8` ids; it publishes nothing). At start-up, **before** any driver starts,
`recover_open(now)` closes every row with `ended_at_ms IS NULL` as `ended_at = min(updated_at, started_at + 3,600,000)`,
reason `restart`, **at most 250 rows per statement, one lock acquisition per statement, until a statement closes fewer than
250**, so a crash costs at most 30 s of end-time accuracy and no event stays "open" forever. A graceful stop feeds
`Shutdown` (rule 8) and drains the writer queue before exit (bounded by `limits.grace`). Ids are allocated by the engine
from a counter seeded at start-up from `sqlite_sequence` (`AUTOINCREMENT` keeps the high-water mark after rows are pruned),
so ids are not reused across restarts **for events that were stored**. An `Opened` that never reached the store (overflow or
a crash before the write) may have its id reused after a restart; a client that saw it holds a stale `epoch` (section 9) and
discards its state on reconnect, so the reuse is not observable. `EventId` is `u64` in core and `i64` in SQLite; the index
converts with a checked conversion (ids stay below 2^63) and refuses a row outside it.

**Start-up never guesses.** If `recover_open` or `next_id` fails (the store is busy, locked or unreadable), the service
retries with the writer's backoff and **does not start the engine or serve any event** (the WebSocket and `/events`
answer `503`) until both succeed. After **10 failed attempts or 30 seconds**, whichever comes first, the wait raises the
health error `events_startup_blocked` (and keeps raising it), so a store that never comes back is loud. An id seed is never invented: a guess that was too low would reuse an id, one that was too
high would burn the id space.

An event in progress at a restart shows as two events (the `restart` one and a new one at the next `Active`); a camera that
does not repeat its state after a reconnect (Dahua has no initial state, ADR 0002 section 3) loses the remainder of that
activity (open risk 5).

### 6. The service (`wardenlens-events`)

Two tasks, a bounded intake queue and a write queue; **the engine task never awaits the store.**

```
drivers --mpsc 1024--> engine task --(same std lock, no await)--> broadcast 4,096 --> WebSocket tasks
                           |                                       open-set + seq
                           +--submit (sync, non-blocking)--> write queue --> writer task --> EventStore port
```

**Engine task.** One task owns the `Engine`. It reads the intake `mpsc` (capacity **1024**, fed by one task per
`(camera, channel)` source; drivers `send().await`, so a full queue pauses that driver, never the video path) and a 250 ms
interval (`MissedTickBehavior::Delay`) in a **`biased` `tokio::select!` that polls the intake queue first**, so a backlog of
signals is always processed before the next tick and a tick never starves a driver (every rule is evaluated at its own
instant anyway, section 3). For each step it does the following, **with no `.await` anywhere in it**:
take the **open-set mutex once per step** (a `std::sync::Mutex`, never held across an await; this is the lock `subscribe` and the
orphan sweep take) and, **for the whole step, with no `.await` while it is held**, do for each transition in order: assign `seq`,
update the open set (and set its dirty flag, section 2), `broadcast::send`, and `WriteQueue::submit(transition)`, a synchronous,
non-blocking call; then release it. The open set, the broadcast and the write queue therefore change together for a whole step
(the orphan sweep below and the subscriber snapshot of section 2 rely on it). The hold is proportional to the step's transition
count: a realistic step has a handful (microseconds); the contrived maximum of section 4 (65,544 transitions) is unmeasured and
makes a subscriber or the sweep wait, never the engine's own step. The engine's work per input is O(log keys) plus its expired
deadlines (section 4) plus about 0.13 microseconds of open-set bookkeeping per transition (M6), so the intake queue does not fill
even at its full 1,024 items (section 10).

**Write queue.** An in-memory map keyed by `EventId` that keeps the latest transition per id plus a FIFO of ids:
- **Coalescing and order.** A new transition for an id already queued replaces the queued one in place (the transition
  carries the whole event), so there is one entry per id and writes stay FIFO per id. An id is written in the order of its
  first appearance.
- **Capacity.** A soft limit of **8,192** entries (one per key at `MAX_CAMERAS`, so every key can have an event in flight
  without a drop). When it is reached, an `Opened` or `Updated` for a **new** id is dropped
  and counted (`events_write_overflow`); the event's later `Closed` carries the whole event and is an upsert, so the row
  appears at close. A `Closed` is **always accepted**, even above the soft limit, up to a hard ceiling of **65,536** entries
  (8 per key at `MAX_CAMERAS`; about 20 MB at roughly 300 bytes an entry); past that the oldest `Closed` is dropped, counted
  (`events_lost_closed`) and raised as a health error.
- **How fast it fills (stated, not hidden).** The worst-case close rate is the bucket rate, 360 per hour per key. At 64
  cameras (512 keys) that is 51 per second and the ceiling fills in about **21 minutes** of a dead store; at `MAX_CAMERAS`
  (8,192 keys) it is 819 per second and the ceiling fills in about **80 seconds** (the soft limit in 10 s). These are
  contrived worst cases (every key flooding at once); a realistic site produces a few events a minute and the ceiling
  takes days.
- **What a drop costs.** **When the ceiling is hit while the store is down, an event can be lost entirely**: a dropped
  `Closed` whose `Opened` was also dropped by the soft limit never reached the store, so there is no row for the sweep to
  close. If its `Opened` was written, the sweep closes the row as `abandoned`; if not, the event exists only on the
  WebSocket it was broadcast on. This is the accepted price of bounded memory, counted in `events_lost_closed`.

**Writer task.** The only caller of `EventStore` (`apply`, `touch`, `sweep_orphans`, `prune`, `recover_open`).
- **Batching.** It takes up to **256 entries or 50 ms of waiting, whichever comes first**, and applies them in **one
  transaction** (one `BEGIN`/`COMMIT`, so one fsync with `synchronous=FULL`), recording **all** their ids as **in flight**
  until the commit returns. Measured (M5, time-ordered rows, SQLite 3.46.1, WAL, `synchronous=FULL`, ext4 on an SSD, 1.05 million
  rows; three runs with the WAL auto-checkpoint off and two with the default): **one transaction per apply 567 to 1,546
  applies/s, which straddles the 819/s worst-case flood rate and so cannot be relied on; batches of 256 about 25,000 (off) and
  15,000 to 16,600 (default auto-checkpoint) applies/s, at least 18 times the flood rate**; batches of 32: 9,900 to 16,300.
  **Lock hold of one batch** (the shared lock is held from `BEGIN` to `COMMIT`): median 8.9 to 9.6 ms in every run; p99 11.5 to
  17.4 ms with the checkpoint off and 32.7 to 33.4 ms with the default auto-checkpoint; maximum 13 to 21 ms off and 34 to 39 ms
  on. Batching is required, not an optimisation.
- **Errors.** It classifies a failed batch:
  - **Transient** (the database is busy, an I/O error, the disk is full): retry the **same batch** with backoff 100 ms,
    doubling to 30 s, **forever** for a `Closed` and **three times** for an `Opened` or `Updated` (then dropped and counted;
    the `Closed` will upsert).
  - **Permanent** (a constraint failure, a conversion the index refuses, a row outside the schema): **drop the offending
    entry, count it (`events_store_permanent_errors`), raise a health error** and retry the rest, because retrying cannot
    succeed and would block every entry behind it; the orphan sweep closes the row if its `Opened` was written.
- **A stuck head is loud.** A retry loop that has failed **10 times or for 30 seconds**, whichever comes first, on the same
  head entry raises a health error (`events_store_stuck`) and keeps raising it until the head is applied or dropped, so a
  `Closed` retried "forever" is never silent.

It refuses a transition whose `seq` is not greater than the last `seq` it applied for that id (kept in memory while the id
is queued, in flight or open). It also runs `touch` every 30 s, the orphan sweep every 60 s and the prune every 300 s
(section 8), each as its own call; **between prune statements, and between sweep statements, the writer applies any waiting
batch first**, and the sweep never runs while a batch is open, so prune and sweep never delay live events by more than one
statement.

**Idempotent, monotonic upsert.** `apply` is `INSERT ... ON CONFLICT(id) DO UPDATE ... WHERE events.ended_at_ms IS NULL`
(section 8): it ORs `sources`, takes `MAX` of `updated_at_ms`, and **never overwrites a non-NULL `ended_at_ms`**. A stale or
repeated write (a retry that succeeded twice, an old `Updated` after a `Closed`, a second `Closed`) is therefore a no-op
(W6), and a retry after a transient fault is safe.

**Orphan sweep.** Every 60 s, **between batches**, the writer reads the rows with `ended_at_ms IS NULL AND updated_at_ms <
now - 90 s`. It then takes the open-set mutex **once** and, in that one acquisition, reads the engine's open ids, the write
queue's ids **and the in-flight ids** (a batch has up to 256 of them), and drops all of them from the candidates; whatever
remains is closed as `abandoned` (`ended_at = min(updated_at, started_at + 3,600,000)`), **at most 250 rows per statement, one
lock acquisition per statement**. The engine updates the open set and submits to the queue inside one step under that same
mutex, so an event cannot be in none of the three sets while its `Closed` is still on its way to the store, and the sweep
cannot close a row that is about to be closed properly (W7). This is what repairs a row whose `Opened` was written but
whose `Closed` was lost (W4).

**Ports and the index.** The index crate has **synchronous** methods (it has no tokio dependency, and its `Index` is one
`Mutex` shared with the recorders and the storage task). The async ports of section 2 are implemented in
`wardenlens-cli::wiring` by `SharedIndex`, which wraps each call in `spawn_blocking`. The consequences, stated here because
the writer is a new client of that lock: each **batch** of up to 256 entries is one transaction holding it for a median of
9 ms (p99 12 to 17 ms with the checkpoint off, about 33 ms with the default auto-checkpoint, M5), and **each prune or sweep
statement takes its own lock acquisition** (at most 250 rows per statement, section 8), so a recorder's `insert` never waits
behind more than one of them. Lock
contention with the recorder is open risk 6.

Because the broadcast precedes the write, a client that receives `opened` and immediately asks `GET /api/v1/events/{id}` may
get a 404 for a few milliseconds, or longer while the store is down. This is documented, not hidden: the WebSocket event
and its snapshot are the authority for live state.

### 7. Driver mapping (how vendor messages become `RawSignal`)

> Amended by ADR 0022 (#948): messages 600 and 696 as a second source of `person`, `vehicle` and `animal`, and `#78` is answered by #975 (ADR 0022 section 8).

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
only when it changes, so the engine sees transitions. **Every driver resets that change-detection state at `Lost` and at
`Connected`**, so the first message after a reconnect re-emits the current level (a Baichuan `MD` that is still on after a
reconnect becomes an `Active` again; without the reset it would be suppressed as "unchanged" and the activity lost). The ONVIF adapter must not sleep between `PullMessages` calls (R7,
section 10) and renews the subscription without emitting `Lost` (the camera's `Initialized` messages re-establish state).
Camera-supplied strings are never copied into an event; the kind is a closed enum, so a camera cannot inject text into the
feed or the database (SEC-2).

### 8. Storage: schema, retention, queries

> Amended by ADR 0017 (#813): two columns, two partial indexes, a statement for a late verdict, and retention rule 0: the 20 latest filtered events per camera (ADR 0017 section 6).

`events` table in `wardenlens-index`, following ADR 0005 section 5 conventions (`STRICT`, no foreign key so removing a
camera does not delete history, no site-identifying column). **Migration number:** the migration list is gapless and
append-only (`migrate.rs`), and `main` is at version 4 today, so this migration is **5 if it merges first**; epic #17's other
schema changes (users, vendor accounts) may take 5 first, so the implementing ticket takes the next free number at rebase
and the content below is number-independent. The `PRAGMA user_version` line is the last statement, as in 1 to 4.

```sql
CREATE TABLE events (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  camera_id     TEXT    NOT NULL CHECK (length(camera_id) BETWEEN 1 AND 32),
  kind          INTEGER NOT NULL CHECK (kind BETWEEN 1 AND 8),
  sources       INTEGER NOT NULL CHECK (sources BETWEEN 1 AND 15),
  started_at_ms INTEGER NOT NULL CHECK (started_at_ms BETWEEN 946684800000 AND 4102444799999),
  ended_at_ms   INTEGER,
  end_reason    INTEGER CHECK (end_reason IS NULL OR end_reason BETWEEN 1 AND 5),
  updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms BETWEEN started_at_ms AND 4102444799999),
  CHECK ((ended_at_ms IS NULL) = (end_reason IS NULL)),
  CHECK (ended_at_ms IS NULL OR ended_at_ms - started_at_ms BETWEEN 0 AND 3600000)
) STRICT;
CREATE INDEX events_camera_start ON events (camera_id, started_at_ms, id);
CREATE INDEX events_start        ON events (started_at_ms, id);
CREATE INDEX events_open         ON events (camera_id) WHERE ended_at_ms IS NULL;

-- Maintained per-camera counts (derived data; section 8 "Retention"). Open rows count too.
CREATE TABLE event_counts (camera_id TEXT PRIMARY KEY, n INTEGER NOT NULL CHECK (n >= 0)) STRICT, WITHOUT ROWID;
INSERT INTO event_counts SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id;
CREATE TRIGGER events_count_ins AFTER INSERT ON events BEGIN
  INSERT INTO event_counts (camera_id, n) VALUES (new.camera_id, 1) ON CONFLICT(camera_id) DO UPDATE SET n = n + 1; END;
CREATE TRIGGER events_count_del AFTER DELETE ON events BEGIN
  UPDATE event_counts SET n = MAX(n - 1, 0) WHERE camera_id = old.camera_id; END;
```

`event_counts` exists because counting by scanning is too slow to hold the shared lock at scale: `SELECT camera_id, COUNT(*)
... GROUP BY camera_id` over the covering index took **68 to 88 ms at 1.05 million time-ordered rows (and 1.75 to 1.86
seconds with an `ended_at_ms IS NOT NULL` filter, which defeats the covering index)**, against **0.4 ms** for the maintained
table (M5). The `AFTER INSERT` trigger does not fire for the update branch of the upsert (checked in M5), so only genuinely new
rows count. **The delete trigger saturates at 0 (`MAX(n - 1, 0)`), so the `CHECK (n >= 0)` can never fail a `DELETE`: a
drifted count can never block pruning.** Drift is repaired, not trusted: at start-up the index compares `event_counts` with
`SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id` **per camera** (one scan, 68 to 88 ms at 1.05 million rows) and
repairs every camera whose count differs from the `COUNT`. **The repair is an explicit start-up call made by `serve`** (an index method, say `repair_event_counts`), **before the recorders,
the storage task, the events writer and the auth refresher are spawned**, so the scan holds a lock nobody is waiting for
(amendment #390, round 2); **and before the HTTP listener starts and before the #59 start-up reconciliation**, which also use the index. It runs in **one `BEGIN IMMEDIATE` transaction** (the comparison and every repair in the same write
transaction, so another process's commit cannot slip in between the scan and the fix). **It is not part of `Index::open` or of
migration**: the CLI opens the same file (`token`, `import`, `config check` and so on), and a CLI process must never pay a
70 ms write scan or take the write lock on open; **CLI opens never run it**. **On `SQLITE_BUSY` (another process, say a CLI command, holds the write lock) the call logs a warning and `serve` continues**: drift cannot block pruning (the saturating delete trigger), so a busy start-up must not stop the server; the next start-up repairs. The index ticket adds a test (a second connection holds a write transaction: the repair returns, logs once and changes nothing). (The round-5 text said only "before serving", which
allowed the scan under a recorder's insert; round 1 of the amendment put it in `Index::open`, which would also have run it in
every CLI process.) A cheaper pre-check would be `SUM(n)` against `COUNT(*)` (7.4 ms), but it misses compensating drift
between two cameras, so it is not the check; the index crate also has a test that after any random sequence of
upserts and deletes `event_counts` equals `GROUP BY`.

**Upsert (`apply`), the only writer of event rows.** `:u` is `at.wall`; `MAX(:u, :st)` is what keeps a backward wall step
from violating the `updated_at >= started_at` CHECK:

```sql
INSERT INTO events (id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms)
VALUES (:id, :c, :k, :s, :st, :en, :r, MAX(:u, :st))
ON CONFLICT(id) DO UPDATE SET sources = sources | excluded.sources, ended_at_ms = excluded.ended_at_ms,
  end_reason = excluded.end_reason, updated_at_ms = MAX(events.updated_at_ms, excluded.updated_at_ms)
WHERE events.ended_at_ms IS NULL;
```

It never changes `camera_id`, `kind` or `started_at_ms`, and a row that already has `ended_at_ms` is not touched. `touch` is
`UPDATE events SET updated_at_ms = MAX(updated_at_ms, :now) WHERE id IN (...) AND ended_at_ms IS NULL`.

`end_reason` codes (append-only): 1 `stopped`, 2 `max_duration`, 3 `source_lost`, 4 `restart`, 5 `abandoned` (the orphan
sweep). The CHECKs and queries here were run on SQLite 3.46.1 with synthetic rows (appendix, M3): a kind outside 1 to 8, a
zero source mask, an end without a reason, `ended < started`, a 2 hour duration, reason 6 and an `updated_at` before
`started_at` are rejected; reason 5 is accepted; the upsert ORs the sources, keeps the first close under a stale write, a
second close and a close over `abandoned`, and clamps `updated_at` for a backward step. The 3,600,000 ms bound equals the top
of the `max_open` range, which is why `max_open_secs` may not exceed 3,600 (its minimum is 60). Size: about 60 bytes of data and three index
entries, roughly 200 bytes a row.

**Retention** (`EventStore::prune`, run by the writer every 300 s; each statement deletes at most 250 rows and takes its own
lock acquisition; **at most 250 rows per statement**, chosen so that a statement's whole `BEGIN` to `COMMIT` is p99 at most 50 ms, M5 and rule 3). An open event is never pruned. A **closed** event is deleted when:

1. **Recording rule (the ticket's rule).** Its camera has at least one segment and `ended_at_ms` is before the `started_at_ms`
   of the camera's **oldest remaining segment** (`SELECT MIN(started_at_ms) FROM segments WHERE camera_id = ?`, the first
   entry of `segments_camera_start`). An event whose video is gone from every tier is history without a picture. A camera
   without segments does not match (`NULL`): a new camera or a stopped recorder does not wipe its events. The rule reads
   the oldest segment's start, which only the storage tick's own deletions move, so a wrong wall clock cannot trigger it.
2. **Per-camera row cap (replaces the ticket's global row cap).** If a camera has more than `events.max_rows_per_camera` rows
   in `event_counts` (default **20,000**, 100 to 200,000), the oldest **closed** rows of that camera by `(started_at_ms, id)`
   are deleted down to the cap, through the indexed path `events_camera_start`, with the same `LIMIT 250` statement as rule 3
   (below), repeated until the camera is at its cap or a statement deletes fewer rows than its `LIMIT`. A global cap let one flooding camera push
   every other camera's history out; per camera, the flood stays in its own budget (W8). At the bucket rate (360 per hour per
   kind, 8 kinds) a flooding camera fills its 20,000 rows in under 7 hours, and nobody else loses a row. The cameras over their
   cap come from `SELECT camera_id FROM event_counts WHERE n > :cap` (0.4 ms). The cap orders by `started_at_ms`, so rows
   stamped during a **backward clock step** (small `started_at_ms`) are evicted first; accepted, as their times are the least
   trustworthy.
3. **Global backstop.** The per-camera cap alone allows `MAX_CAMERAS x 20,000` = 20.48 million rows (about 4 GB at 200 bytes)
   if every camera floods, and **the backstop governs whenever the per-camera caps sum above it**: that is, whenever
   `cameras x max_rows_per_camera > 1,000,000`, which with the default is any site above 50 cameras. A constant backstop of
   **1,000,000 rows** (about 200 MB, not configurable; the 1,000,000 is read from the maintained counts) therefore applies
   last. A run does this, with **no fixed total statement budget**: the work of a run is the set of quotas computed from the counts
   it read once (**one pass per run**, below), so it deletes what those quotas say and no more:
   1. read `event_counts` **once** (all cameras, 0.4 ms; never a scan of `events`) and compute, in memory and outside any
      lock, how many rows each camera gives up so that the total is at most the backstop **by lowering the largest cameras
      first** (water-filling: the largest camera is cut to the level of the next largest, then those two together, and so on;
      a pure function in core with a test, 96 ms in the Python probe, microseconds in Rust);
   2. execute the cuts **per camera through the indexed path**, `DELETE ... WHERE id IN (SELECT id FROM events WHERE
      camera_id = ? AND ended_at_ms IS NOT NULL ORDER BY started_at_ms, id LIMIT 250)`, each statement its own transaction and
      its own lock acquisition; the writer applies any waiting batch between statements.
   **One pass per run.** The run reads the counts once, computes the cap quotas (rule 2) and the backstop quotas together, and
   executes each camera's deletes **once**: a camera's loop **stops as soon as a statement deletes fewer rows than its
   `LIMIT`** (the camera has nothing older left to delete), so a camera that cannot give up its quota cannot spin, and nothing
   re-reads the counts within the run; the next run (300 s later) starts again from fresh counts.
   Measured at **1,056,158 time-ordered rows over 1,024 cameras** (M5): the run deleted 56,158 rows in 1,100 statements at
   **9,700 to 12,800 rows/s with the WAL auto-checkpoint off and 15,000 to 15,600 with the default, at least 11 times the
   819/s worst-case flood rate**.

   **Lock-hold target (restated in amendment #390).** The target is stated on the **whole statement, `BEGIN` to `COMMIT`**:
   **p99 at most 50 ms; measured p99 10.5 to 16.3 ms** (median 2.6 to 5.0 ms). It is a p99 and **not a bound**. The **maximum
   was 43 to 126 ms** (checkpoint off: 54, 104, 126 ms; default auto-checkpoint: 43 and 45 ms) and is an **unbounded tail that
   grows with the pages the statement dirties**: a 250-row delete commit appends about **509 WAL pages (2.04 per row)**, against
   6 for a one-row insert (M7; the round-5 adversary measured 506 against 5). So the commit's tail is **the statement's own
   work, scaling with `LIMIT`, and not a cost every writer on the shared connection pays** as the round-5 text said; the
   earlier "own work at most 50 ms, 7.2 ms maximum, excluding the commit" figure measured the `DELETE` execution only and is
   dropped as a target. **The checkpoint-off runs were worse, not equal**: whole-statement median 3.3 to 5.0 ms against 2.6,
   maximum 54 to 126 ms against 43 to 45, `COMMIT` median 2.8 to 4.6 ms against 2.1 to 2.2 (M5 table), and the WAL grew to
   82,528 pages (330 MB); what the default checkpoint adds is visible in the writer batches (p99 about 33 ms against 12 to 17 ms).
   **If the index ticket's recorder-latency measurement (open risk 6) needs a shorter tail, it lowers `LIMIT`**, which lowers the
   pages per commit in proportion; 250 stays the default until that measurement says otherwise. **The checkpoint policy is owned
   by ADR 0005 and the index ticket** (open risk 6). Nothing here depends on a camera being large or small; a flooding camera is
   also the largest, so it pays first, and a quiet camera is touched only when every camera is large. There is **no age rule**:
   nothing in this ADR deletes an event because of the wall clock, so no clock error, forward or backward, can delete history;
   storage is bounded by rules 1 to 3 alone.
   **Interplay of the two caps.** `events.max_rows_per_camera` is validated at config load to its bounds (100 to 200,000, so
   one camera is at most 20 percent of the backstop) and the service logs the effective regime at start-up ("per-camera cap
   governs" or "global backstop governs: cameras x cap > 1,000,000"); there is no setting that disables either.

Prune is **not** run by the storage tick (second deviation): the storage task is a blocking thread that owns the segment
index and `tier` writes and is generic over file and usage ports (`StorageLoop<I, F, U>`), and an event outliving an eviction
by up to five minutes costs nothing. The recording rule still reads exactly what the storage tick changes (the segment
rows). A pinned-clip feature will add a `pinned` column in a later migration and exclude pinned rows from rules 1 to 3.

**List query** (`EventLister::list`, for `GET /api/v1/events`): keyset order `started_at_ms DESC, id DESC`. An event can
start before `from` and still overlap, but never by more than its maximum duration, so the query adds the lower bound
`started_at_ms >= from - 3,600,000` and the plan stays `SEARCH events USING INDEX events_camera_start (camera_id=? AND
started_at_ms>? AND started_at_ms<?)` instead of scanning the camera's history. The range is half-open but **the end of an
event is inclusive**: a row is selected when `started_at < to` and `ended_at >= from` (an open event: `started_at < to`). So
**`from == to` is accepted**, and `[t, t)` selects the events that span the instant, `started_at < t <= ended_at`; one that starts
at `t` is not selected, one that ends at `t` is (amendment #408; test
`from_equal_to_selects_events_spanning_the_instant_but_not_one_starting_at_it` in `wardenlens-core`). The cursor is opaque, at
most 256 bytes and bound to the filter that issued it (as ADR 0005's segment cursor is bound to a camera); a malformed or foreign cursor is a
client error, not a 500.

### 9. The event WebSocket

> Amended by ADR 0017 (#813): events carry `verdict` and `filter_reason`; an `updated` may concern a closed event (ADR 0017 section 8).

**Scope.** This section is the **event socket only**: route `GET /api/v1/events/ws`, key `api.event_ws_max_connections`.
**Every limit below applies to the event socket alone.** Live video (owner ruling: fMP4 over WebSocket for internet clients)
gets its own route, framing, limits and ADR (0008); nothing here (4 KiB messages, close on a binary frame, the connection
cap) constrains it. What the two sockets share is **plumbing only**: the `ws` dependency, `serve_connection_with_upgrades`,
the permit hand-off and the self-observed shutdown described under "Plumbing".

**Transport (owner ruling of 2026-11-29, quoted above).** The event socket is **`wss` on the TLS listener** and plain `ws`
**on loopback only**; a non-loopback listener never accepts the upgrade in plain HTTP (ADR 0009 owns the listener and its
TLS; this ADR adds no TLS key). The upgrade is an **HTTP/1.1** `Upgrade: websocket` request, negotiated on the TLS listener
through **ALPN `http/1.1`** (the TLS listener also serves `h2` to other clients; a WebSocket client offers `http/1.1` only).
There is no RFC 8441 extended CONNECT over HTTP/2, consistent with ADR 0008. So the server's WebSocket path is HTTP/1.1,
but the listener is not "HTTP/1 only".

**Auth.** Authentication happens **before** the upgrade through the same principal extractor as the REST routes (today
`Authorization: Bearer wl_...`; later sessions, per the owner ruling and ADR 0009). The refusals run in this **order**:
**auth, then `Origin`, then the per-principal cap, then the global cap**; each is checked before the next and **a refusal
never holds a permit** (the connection permit is moved into the socket only after all four pass, below). Whatever credential
is used:

- Credentials are **never** accepted in the URL or in `Sec-WebSocket-Protocol` (logs, history, proxies). A browser cannot set
  `Authorization` on a WebSocket, so the browser UI relies on the session cookie mechanism; scripts use the header.
- **`Origin` follows cross-ADR ruling R1, owned by ADR 0009** (the allowed set, its keys and the (scheme, host, port)
  comparison are defined there, not here): a cookie-authenticated upgrade **requires** an `Origin` in that set; a bearer-token
  client may omit it, and when it sends one it must be in the set. A missing or foreign `Origin` is `403`. Until the session
  mechanism exists only header-token clients can use the route (safe default).
- **The principal is re-validated every 30 s, off the send path.** Re-validation runs on **its own task**: **one task per
  socket, or one shared sweeper that runs its checks concurrently** (a sequential sweeper would make the 16th socket's check
  wait behind 15 others, up to 75 s of timeouts, and fail its periods for a reason that is not the store's). It is **never
  awaited in the send loop** and has a **5 s timeout** per attempt, so a slow or stalled credential store can delay nothing that
  is sent. **At most one re-validation is outstanding per socket**: a timeout abandons the wait, not the blocking lookup under
  it, so while the previous lookup has not returned the next period is **skipped and counted as a failed period**. The outcomes:
  - a **definite negative answer** (the token is revoked, the token has expired, or the session has ended) closes the socket with
    **4401**, and the UI may show a login prompt. The web UI (#653) shows it when the page's session token is still the one the
    socket was opened under; if the token moved on (a CSRF refresh, or the same user's newer sign-in in another tab) it cannot
    tell which session was revoked, so it re-fetches the session through its hooked client first: a `401` shows the login
    prompt, a valid session reconnects at once under the current token, and a failed or timed-out (10 s) re-check is retried after the
    reconnect backoff (the socket is not reopened meanwhile: a revoked session's upgrade is refused with `401`). While the
    re-check runs the page shows "connecting". If the re-check's `401` arrives after the page's token moved again, the page
    reconnects under the newer token and that connection's own `4401` decides.
    **A revoke that lands while the socket is down (#657)** reaches no open socket: every reconnect upgrade is refused with `401`,
    which the browser reports as close 1006 with no frame, the same as a network that is down. So the page counts consecutive
    closes that are 1006 on a connection that received no frame; the second one (`REFUSED_RECHECK_AFTER` = 2) runs the same
    re-check instead of reconnecting after the backoff, and any other close code, any frame, or a re-check answer starts the
    count over. A `401` shows the login prompt; a valid session reconnects **after the backoff** (the refusals were not a revoke, and a
    full server, a fifth tab or a proxy refuses the same way, so the `Retry-After` floor still applies; the "at once" above is
    only for the re-check a `4401` started); a failed re-check is retried after the backoff as above. Every upgrade attempt
    waits at least the `Retry-After` floor (5 s) after the one before, so a flapping network costs at most one session `GET`
    per two refused attempts, and two such `GET`s are at least 10 s apart; one re-check runs at a time;
  - a **store error, a timeout or a skipped period** is *not* an answer: the socket stays open and the check is retried next
    period; **after 3 consecutive failed periods the socket closes with 1011** (server error), and the UI must show "server
    busy, retrying" and reconnect with backoff, **not** a login prompt. A success resets the count. **When the 1011 lands**
    (amendment #390, rounds 2 and 3): re-validation ticks are **fixed-rate**: a `tokio::time::interval_at(L0 + 30 s, 30 s)` per socket (or per
    sweeper entry), where `L0` is the start of the upgrade's own credential lookup (amendment #490: not the instant the upgrade
    completed, which would push every tick, and so the 1011, later by as long as that lookup took, up to its 2 s deadline, past
    `L + 95 s`), with **`MissedTickBehavior::Skip`**, never "sleep 30 s after
    the check" and never a plain `interval` (whose first tick is immediate and would double the upgrade's own lookup), and the check
    runs in its own spawned task so a slow check never delays a tick. **`L` is the tick instant at which the socket's last
    successful check started; for a socket with no successful re-validation yet, `L` is the start of the upgrade's own credential
    lookup** (the lookup that admitted it counts as the last successful check).
    The periods are 30 s apart, so the first
    failed period is the tick at `L + 30 s`, the third at `L + 90 s`, **plus up to 5 s if that third attempt itself times out**:
    **the close lands at `L + 90 s` to `L + 95 s`**. Measured **from the stall** (which began after `L` and before `L + 30 s`)
    that is **about 60 to 95 s**, and **about 90 s (95 s with a timing-out third attempt) under a stall that begins right after
    a check**. There is no lower bound of 90 s from the stall (the round-1 text said so, wrongly). W1 asserts the window **per
    socket, relative to that socket's own last successful check**, starting the stall right after one.
  - **The credential lookup on the request path** (the authentication of the upgrade before the handshake, and of every REST
    request) has a **timeout of 2 s** (the lookup and upgrade deadline of ADR 0009 section 7, "Timeouts"; ADR 0009's 2.5 s is for write steps, and auth-path writes share these 16 lookup permits, #404) and answers **`503` with
    `Retry-After: 5`** only when that deadline passes, never a hung connection, never `401` (it is not an answer), and **holds no
    socket-cap permit** (the order above). **In form A (below) the lookup is a blocking call, and a timeout abandons the wait but
    not the thread.** So **one semaphore of 16 "lookup permits" covers every form-A credential lookup on the request path** (the
    REST routes, this socket's upgrade and, by reference, the ADR 0008 video socket's and clip/download authentication; a "lookup
    permit" is not a "connection permit", the 256-permit accept-loop semaphore of section 9 "Plumbing"): a request takes a lookup
    permit with `acquire_owned()` **before** it starts the blocking call, and **one absolute deadline covers both waits**
    (amendment #408): `deadline = start + 2 s`, read once before the permit wait, then `timeout_at(deadline, async { acquire the
    permit; await the blocking lookup })`. Two timeouts of 2 s would let a request whose permit comes at 1.9 s answer at 3.9 s.
    The test, on a paused clock: a permit at 1.9 s and a lookup that never returns give the `503` at 2.0 s. (Today
    `IndexCell::run` in `wardenlens-cli` uses the one deadline for the permit and for the index lock, but awaits the closure
    without a timer: a statement that already holds the lock can answer later, by the 0.5 s busy timeout of ADR 0009 amendment
    #420, or by as long as the disk hangs, up to the 30 s request timeout. And **a session cookie makes two reads**, the session and
    then its user (`authenticate_cookie` in `wardenlens-api`), each with its own 2 s: two waits of 1.9 s answer at 3.8 s.) **The one deadline
    covers both reads:** the second gets what the first left. Test, on a paused clock: a first read of 1.9 s and a second that never returns
    give the `503` at 2.0 s.
    A healthy lookup that merely waits behind a normal lock hold (9 to 126 ms, M5) therefore **waits and succeeds**; **it is
    not refused** (an earlier round used `try_acquire` and a `503` at once, which would have refused healthy traffic). The request
    answers `503` with `Retry-After: 5` **only when the 2 s deadline passes** without a permit or an answer.
    **The permit is moved into the blocking closure and released inside it**, when the lookup actually returns, and never when
    the awaiting future times out or is dropped (otherwise a stall leaks one thread per attempt without bound), so the permits
    bound the blocking threads at 16 whatever the deadline does. This also bounds the REST lookups, which would otherwise stay
    unbounded until ADR 0009 section 7.
    **The requests that wait for a permit are bounded by the 64 in-flight slots** (ADR 0008 section 4, ADR 0004 section 9), not by
    the 256 connection permits: a request takes its slot before authentication and keeps it while it waits (amendment #408). During
    a stall each such slot is therefore held for the 2 s deadline, and when all 64 are, **a request that needs no credential
    (health, the UI files, a login) waits for a slot too**, up to `api.slot_wait_secs` (default 10), then `503` with
    `Retry-After: 5`. That is accepted: the slots free themselves every 2 s, and a second limit for public routes would be a
    second pool to size. The test: 64 lookups against a held lock, then a health request, which is answered once the first slot
    is free, and `503` at `api.slot_wait_secs` if none is. (Today `wardenlens-core` validates that key but the router's
    `ConcurrencyLimitLayer` does not use it, so the wait for a slot has no bound of its own.)
    **The bound on outstanding blocking lookups, for the event socket** (amendment #490, replacing "16 plus the sockets open
    since the stall began"): **at most 16**. A re-validation lookup is **not** outside the permits: it takes a lookup permit
    like every other form-A lookup, from the **authenticated share**, because the socket has already authenticated (ADR 0009
    section 7's split of the 16, decided in #420: an unauthenticated caller can hold at most 12 of them, and the other 4 are
    reserved for authenticated callers, which a re-validation is). So **a flood of unauthenticated lookups cannot fail a
    re-validation period** (it can never hold more than the 12), and the blocking threads of every lookup, the re-validations
    included, stay at 16 whatever the deadline does. One re-validation is still outstanding per socket at most (above), and
    **a socket must never be held open until its lookup returns**: the 1011 close at `L + 90` to `L + 95 s` does not wait for an
    abandoned lookup, which keeps its permit until the store returns (so the count of 16 includes lookups of sockets that have
    already closed, and a period that finds no permit within its 2 s deadline is a failed period like any `503`). The
    **process-wide bound** is also 16 for every form-A credential lookup, those of ADR 0008's long-lived responses (which
    follow this section exactly) included; the joint invariant of this section still caps the long-lived responses at 128.
    W1, with its 16 sockets, asserts an **instrumented outstanding-lookup count** (a counter incremented when
    the blocking closure starts and decremented when it returns; **this counter also counts the auth-write closures of ADR 0009 section 7 rule 1 and (since #410) the request-path route closures of rule 4, which share the 16 permits**; **not** the runtime's thread count, which also holds the writer's
    stalled `apply` and lingering idle threads) **at most 16 over the whole 120 s** and that it **falls to 0 when the stall is
    released**. In form B the lookup is a snapshot read and needs no permit.
  **Where re-validation reads (ADR 0009 section 7).** Today (**form A**) the credential lookups (`TokenStore`) go through the
  **same `Mutex<Index>` as the event writer** (`SharedIndex`), so a stalled index stalls re-validation too: this is why a failed
  check must not close the socket, and why W1/W2 run past one period with the token store on the stalled lock. **ADR 0009
  section 7 (form B) replaces that read with an in-memory principal and revocation snapshot** (the durable fix of open risk 12):
  the 30 s re-validation reads the snapshot and never the index, so (a) **the 1011-after-3-failed-periods rule applies to cache
  or store unavailability as ADR 0009 section 7 defines it**: a snapshot that is *too stale* (not refreshed for 300 s) or a
  failed read is an error and counts as a failed period, while a snapshot that is merely stale (60 to 300 s) still answers; and
  (b) **while the cache refresher is stalled, a revocation takes up to 300 s to take effect for new requests, and up to about
  390 s for an open socket, which then closes with 1011, not 4401** (ADR 0009 section 7 rule 4 and its open risk 7 give the
  300 s; the socket adds the three failed periods after the snapshot goes too stale: the first failed period within 30 s of
  the 300 s mark and the third 60 s later, a snapshot read failing at once so no 5 s timeout, at most 90 s). With the snapshot
  a stalled *store* therefore no longer fails re-validation until the snapshot is more than 300 s stale. Both are scenarios W1
  and W2b below, each in its two forms. `admin` and `viewer` may both read.

**Limits (event socket only).**

| limit | value |
|---|---|
| open event sockets | `api.event_ws_max_connections`, default 16, **1 to 64**; the next upgrade gets **`503` with `Retry-After: 5`** |
| per principal | 4 sockets per principal; the next one gets **`429` with `Retry-After: 5`**; the cap is **`api.event_ws_per_principal`, default `min(4, api.event_ws_max_connections)`, range 1 to 16, and a value above `api.event_ws_max_connections` is refused at config load** (a per-principal cap above the global cap could never be reached; it is refused, as ADR 0008 section 7 refuses an inconsistent cap, not clamped; the `min` default means a small `api.event_ws_max_connections` alone never trips it and needs no warning; section 11). A **principal** is the **token id** for a bearer token and the **user id** for a session (this definition, the 429/503 split and the 1008 rule below are authoritative for every WebSocket in the service; ADR 0008 uses them). Bounds what one stolen or looping credential can hold. **UI guidance:** a browser UI shares **one** event socket across its tabs (a `SharedWorker`, or a `BroadcastChannel` with a leader tab; the web UI uses the latter, "One event socket for all tabs" below, #626), so tabs do not consume the cap |
| inbound | **one number: 125 bytes**, set as both `max_message_size` and `max_frame_size` (125 is the RFC 6455 ceiling for a control frame, so pings and pongs fit and nothing else matters). A larger frame closes with **1009**. Any text or binary data frame, whatever its size, closes with **1008**: the client sends nothing in v1. **Two stated deviations of the library (round 2 of #300):** a text frame whose payload is not UTF-8 is refused by the library itself, so the socket is **dropped without a close frame** (not `1008`, not `1007`); and the library hands the task only a **finished** message, so the first fragment of a fragmented data message is **not seen** until the message completes: an unterminated fragment of at most 125 bytes is held until the pong rule (no pong within 10 s) or a close ends the socket, a **bounded residual** (one 125-byte buffer per socket, inside the per-socket and global caps) |
| outbound message | at most 4 KiB, an **application check** before the send (an event message is about 250 bytes; a larger snapshot is split); not a tungstenite setting |
| write buffer | `write_buffer_size` 4 KiB and `max_write_buffer_size` 16 KiB, so a stalled peer cannot grow a buffer; each message is sent with `send().await` **one at a time** (never `feed` batches) under a 5 s timeout |
| ping / pong | server `Ping` every 20 s; no `Pong` within 10 s closes the socket |
| slow client | a send that does not complete in 5 s: the socket is **dropped without flushing a close frame** (the peer is not reading, so a close frame would only queue behind the stuck data) |
| lifetime | none beyond the re-validation (**4401** on a definite revoke, **1011** at the third failed period, `L + 90` to `L + 95 s` after the socket's last successful check); **1001** on server shutdown |

**Joint invariant (this ADR and ADR 0008).** The sum of the caps of **every class that holds a connection permit for longer
than a request** (the event socket's `api.event_ws_max_connections`, the video WebSocket, HTTP live, clips and downloads, each
cap as ADR 0008 defines it) must be **at most 128** of the 256 connection permits, validated at config load (the service
refuses to start otherwise), so the REST routes always keep at least half of the permits. The event socket's own bound of 64
is part of that sum, not an exemption from it.

**Plumbing shared with live video (and nothing else).**
1. The `ws` feature of axum (section "Owner actions").
2. `wardenlens-cli::wiring::http` serves connections with `auto::Builder::serve_connection`; an upgrade needs
   `serve_connection_with_upgrades` (hyper-util 0.1.21 has it), and `header_read_timeout` and the idle timeout stop applying
   once the connection is upgraded, so the socket carries its own timeouts (the table).
3. **Permit hand-off.** The accept loop's per-connection semaphore permit (ADR 0004 section 9, 256 permits) lives in the
   connection task, which ends when the upgrade completes. The upgrade handler therefore takes the `OwnedSemaphorePermit`
   **explicitly** and moves it into the WebSocket task (`on_upgrade(move |socket| async move { let _permit = permit; ... })`),
   so the socket keeps its permit for its whole life; without it the 256-connection bound would not count upgraded sockets.
   The event socket's own cap and the per-principal cap are acquired before the upgrade and also moved in.
4. **Self-observed shutdown.** `GracefulShutdown::watch` does not see an upgraded socket, so the task selects on its own
   shutdown signal (a `watch` channel from the accept loop) and closes with 1001. The implementing ticket adds an
   integration test with 16 sockets plus one stuck socket across a graceful shutdown (it must finish within `limits.grace`).

**Dependency (new; Owner actions).** axum's `ws` feature is `["dep:hyper", "tokio", "dep:tokio-tungstenite", "dep:sha1",
"dep:base64"]` (read from the cached `axum-0.8.9` manifest), with `tokio-tungstenite = "0.29.0"` and `sha1 = "0.10"` while
the workspace lock has `sha1 0.11.0`: a second `sha1` enters the tree (`multiple-versions = "warn"` in `deny.toml`, a warning).
`tungstenite` is not in this host's cargo cache, so the **unique-crate delta and the licence check could not be measured
here**; see "Owner actions". Enable `ws` only in `wardenlens-api` with `default-features = false`, and set `max_message_size`,
`max_frame_size` and `max_write_buffer_size` explicitly (`WebSocketUpgrade` methods present in 0.8.9; the tungstenite
defaults of 64 MiB and 16 MiB are not acceptable, SEC-2).

**Messages.** The message schemas are owned by this ADR (cross-ADR ruling R4) and are committed as the JSON Schema file
**`crates/wardenlens-api/events-ws.schema.json`**, with a test in `wardenlens-api` that serialises every message type from the
Rust types and validates it against the file (and the reverse: the file's `type` list equals the Rust enum). The file lives
under `crates/` rather than `docs/` because the test embeds it and the Docker build context contains `crates/` (ruling R5);
`docs/` carries only this ADR's description. ADR 0010's contract check validates the UI's WebSocket types against this file,
not against OpenAPI. The JSON Schema validator is a dev-dependency decision for that ticket (licence through cargo deny, as for
every dependency). JSON text frames, UTF-8, one object per frame, each with `"v": 1` and a `"type"`. Clients ignore unknown
`type` values and unknown fields. The type names **`camera_health`** and **`storage_alert`** were reserved here for "camera health and storage alerts";
**their payloads are now defined (task #300) in `crates/wardenlens-api/events-ws.schema.json`**, which is the contract
(the ADR does not restate them). They are fed from the `CameraStatus` and `StorageStatus` ports and carry ids, states and
percentages only. They have **no `seq`**: the snapshot and the subscription are taken under one lock, so a live message after a
snapshot neither repeats nor misses a change; `seq` belongs to `snapshot` and `event` (#313). **Obligations for #313:**
the events `snapshot` joins the connect sequence (`hello`, then the full snapshot: `camera_health` and `storage_alert` messages
plus the events snapshot), and **`resync` is socket-wide** ("replace your whole view with the full connect snapshot that follows",
every kind of message), so a `resync` followed by the connect snapshot is the only recovery for any message type. **No other
ADR may depend on these two types for correctness beyond the schema file.**

```json
{"v":1,"type":"hello","epoch":"9f3a6c2e41d07b58","server_time":1764410000123}
{"v":1,"type":"snapshot","seq":0,"events":[ <event>, ... ],"more":false}
{"v":1,"type":"event","seq":42,"change":"opened","event":<event>}
{"v":1,"type":"resync","reason":"lagged"}
```

`<event>`, the same object as REST (`started_at` and `ended_at` are UTC Unix ms integers, like `/recordings`):

```json
{"id":4711,"camera":"cam-a","kind":"person","sources":["onvif","baichuan"],
 "started_at":1764410000123,"ended_at":null,"end_reason":null,"truncated":false}
```

`change` is `opened`, `updated` or `closed`; `end_reason` is `stopped`, `max_duration`, `source_lost`, `restart` or
`abandoned`. `epoch` is a **per-boot random 64-bit nonce** (16 hex characters from `getrandom`), not a time: two boots can
never share one, whatever the wall clock did. `server_time` is informational.

**Connect sequence.** `hello`, then `snapshot` (all currently open events, at most one per key: 8,192 at `MAX_CAMERAS`, about 2 MB in at most 500 or so messages, split into several
`snapshot` messages with `"more":true` on all but the last if one would exceed 4 KiB), then `event` messages. A snapshot's
`seq` is the `seq` of the **last transition already reflected in the open set** (0 if none since boot), so the client
applies only `event` messages with a larger `seq`. The snapshot is taken **between two engine steps, never inside one**
(the whole-step lock of sections 2 and 6), which is what makes that statement true when one step carries several transitions (W13). A changed `epoch` on reconnect means `seq` restarted: the client discards
its state and uses the snapshot, and reads `GET /api/v1/events?from=` for history it missed. Closed events are **not**
replayed over the socket; history is the REST list's job.

**Lag.** The feed is a `tokio::sync::broadcast` of capacity **4,096** transitions. One step can emit up to 8 x keys + 8
(section 4), 65,544 at `MAX_CAMERAS`, which does not fit and is not meant to: such a step (every key with four pending opens
and four tokens back, or a `Shutdown` with every key open) is contrived, and **a burst beyond the capacity turns into a
`resync` for the subscribers it overruns, by design**; the engine, the write queue and REST are unaffected. Any step on a
site with a handful of open events (a few transitions, or a `Shutdown` with those few open) fits many times over, so a
subscriber is lagged by being slow, not by one step. **A `Shutdown` or a `max_open` coincidence with more than 4,096 events
open is also over the capacity and is a `resync` for every subscriber** (section 2 "Worst cases"): it needs thousands of
simultaneously open events, which a realistic site does not have, and the `resync` handles it by design. A slow subscriber gets `RecvError::Lagged(n)` (M1: capacity
4 and 10 sends gave `Lagged(6)` and then the oldest retained message). The socket task sends **`resync`, which means
"replace your whole open set with the snapshot that follows; drop any event you hold as open that the snapshot omits"**, then a
fresh `snapshot` taken together with a new subscription (one `std` lock, no `.await` held across it, section 6), and
continues. It never closes for lag, never buffers on the subscriber's behalf, and the engine is never slowed by a subscriber
(`send` does not block; with no subscriber it returns an error the service ignores, M1).

#### One event socket for all tabs of a browser (amendment #626)

The "UI guidance" of the per-principal row (a browser UI shares one event socket across its tabs) is now a rule of the web UI.
Before this amendment the Recent page and the Live grid each opened their own socket, so a fifth tab of one user got `429`.

**Choice: Web Locks election plus a `BroadcastChannel`, not a `SharedWorker`.** A `SharedWorker` needs its own script
in the wasm build (a second wasm instance or a separate JS file served and pinned by the CSP; ADR 0010 builds one module and
serves no other script), and a worker cannot read the page's session token, which every rule below needs. Web Locks give an
election that the browser itself ends when a tab closes or crashes, which no timer in the page can do. The shared state is the
socket's own frames, which are small and already parsed by the page's `event_stream::Session`.

**Groups.** A tab shares with the tabs of the *same session token*, never with the origin as a whole.
`tag = session_tag(token)` is 16 lower-case hex characters, FNV-1a (64 bit) of the CSRF token the page holds when it opens a
connection (`EventLink::open` reads it at every (re)connect, W2b). The tag is an equality label, not a secret and not a
credential: it is not sent to the server and it is not invertible in any way the page relies on. Both the lock and the
channel are named `wardenlens.events.<tag>`. A tab whose token differs (a different user signed in in another tab, a CSRF
rotation the other tab has not seen) is in another group, so **no tab can receive frames of a session it does not hold**; this
holds by name, before any message is read. Every message also carries `s` (the tag) and a receiver drops one whose `s` is not
its own.

**Rules (S1 to S14). Each is a testable statement.**

- **S1, election.** A tab asks for the lock `wardenlens.events.<tag>` with `ifAvailable: true`. Granted: the tab is the
  **leader** and holds the lock for as long as its connection (below) lives. Not granted: the tab is a **follower**. There is at
  most one leader per group, because the browser grants a lock to one holder.
- **S2, the leader owns the only upgrade.** The leader opens the real socket exactly as an unshared page does (same URL, the
  same 8 KiB text limit, the same close codes). A follower never opens an event socket while it follows. In a group, the server
  sees one upgrade per connection attempt however many tabs there are.
- **S3, framing.** Messages on the channel are JSON text, one object each, `"v": 1`, a kind `k`, the tag `s`, and an id `lead`
  (the leader's 16-hex instance id) where the sender is a leader. Kinds: `join` (`from`: the follower's 16-hex id), `ack`
  (`lead`, `to`), `frame` (`lead`, optional `to`, `text`: one server text frame, byte for byte), `beat` (`lead`, S13), `ping` (`from`: the follower's
  16-hex id, S13) and `close` (`lead`, `code`).
  Unknown kinds, other versions, a missing or wrong-kind field, an id that is not exactly 16 lower-case hex characters, a code
  outside 1000 to 4999, a `text` over `MAX_TEXT` (8 KiB), a message over `MAX_ENVELOPE` (`6 * MAX_TEXT + 256`, so any
  allowed `text` fits even if every character is escaped) and anything that is not a JSON object are **dropped silently**; the
  channel never closes or panics on them. Unknown fields are ignored. A leader never relays a frame it did not receive from its
  socket (except the replay of S5), so a follower sees only what the server sent.
- **S4, join.** A follower sends `join` once per connection, after it has its lock answer. The leader answers each `join` with
  an `ack` addressed to the joiner, then the replay of S5. A follower that gets no `ack` within `JOIN_TIMEOUT_MS` (3 s) gives
  up on sharing **for that connection** and opens its own socket (S11).
- **S5, a consistent start.** The leader keeps a pure model (`Relay`) of its connection: the raw `hello`, the open events
  (by id, at most `MAX_SNAPSHOT_EVENTS` = 500, as `Session` keeps; **at the cap a new open event is left out of the model**,
  while a follower that was already listening applies it, so a joiner after that point lacks it until the next snapshot: the
  bounded loss a page has at the cap, taken instead of an unbounded set) and the last `seq`, updated by every frame it
  receives (`event` messages with a `seq` not above the model's are ignored, as `Session` does). The replay for a joiner is the
  stored `hello` followed by the model as `snapshot` parts of at most 4 KiB each (`more` true on all but the last, `seq` the model's;
  one empty part when nothing is open), all addressed to the joiner. Sizes are exact: the frame's fixed part is measured with the
  model's `seq`, so an event is left out of the replay only when its own `snapshot` frame would be over `MAX_TEXT` (8 KiB, which a
  page ignores), that is, a live `opened` frame of exactly `MAX_TEXT` bytes (its `snapshot` frame is one byte longer); an event
  that alone is over 4 KiB gets a part of its own. If the leader's snapshot is still arriving, the replay is
  the stored `hello` and the raw parts received so far (all `more: true`; the leader keeps only a part that brought events, stops
  keeping parts once the events of the snapshot reach `MAX_SNAPSHOT_EVENTS` and keeps at most that many parts, so a snapshot that
  never ends cannot grow it, and parts with no events never crowd out a later part that has some),
  and the rest follows as live frames. If the leader has no `hello`
  yet, the replay is empty and the follower waits for the broadcast `hello`. So a joiner always sees `hello`, then a snapshot
  that is complete when it finishes, then every later frame once, in the leader's order: the same sequence an unshared page
  gets from the server. **Residual:** the replay is of the open events only, so a `camera_health` or `storage_alert` frame the
  leader's page saw is not replayed to a later joiner (no UI consumer of a follower reads either today; the next frame of that
  kind reaches it live); and a follower that is mid-join (its `join` posted, no `ack` yet) when the leader is dropped and parks
  (S14) ignores the old leader's `close` (it is bound to nobody) and the new leader never read its `join`, so it opens its own
  socket after `JOIN_TIMEOUT_MS` (S4); a cap slot and one session restart, once.
- **S6, the follower's gate.** A follower hands **nothing** to its page until it has seen a `hello` from its leader. It binds
  **only** to the first `lead` whose `ack` is addressed to it, and **drops every frame before that ack**, broadcast or not: such a
  broadcast frame is the leader's live stream from before it read the `join`, and the replay that follows the `ack` carries
  all of it, so taking both would play it twice (the channel keeps one sender's messages in order: `ack`, replay, then live
  frames, each once). It ignores every other `lead` afterwards (a frame of a former leader after a takeover is dropped), frames
  addressed to another follower, and broadcast frames before the `hello`. After a `close` of its leader it hands over the close and nothing else, ever (one close
  per connection).
- **S7, what a close means in a follower.** The leader relays every close of its socket as `close` with the same code, and
  releases the lock at once. The follower hands that code to its page as the close of its connection: `EventLink::on_closed`
  runs unchanged, so `4401` is the revoke rule of #653/#657 applied to the follower's **own** token, `1011` shows the Busy notice
  until the next snapshot, `1008`, `1011` and `1013` wait at least the `Retry-After` floor, and a refused upgrade (1006 with no
  frame) counts towards the re-check of #657. The backoff, the failure count and the re-check state stay **per tab**: they are not
  shared, and a tab's own timers decide when it asks for the lock again. The tab that asks first becomes the leader and makes
  the next upgrade; the others follow it, so one close costs the group one upgrade, not one per tab.
- **S8, takeover.** A follower also queues a waiting request for the same lock (with an `AbortSignal` it aborts when it ends). When the
  leader's tab closes, crashes or navigates away, the browser releases the lock and the queued request is granted: the follower
  releases it again at once and, after `LEADER_GONE_GRACE_MS` (200 ms), hands its page the close code `1001`, unless the
  leader's own `close` (with its real code, say `1011`) arrived first: a leader that ends normally sends it before it releases the lock,
  the browser does not order the channel against the lock, and only one close is ever handed over. The page then reconnects as after any close: after `reconnect_delay_ms(failures, jitter)`,
  which is 0.5 to 1 s for a connection that had been up 10 s or more (`STABLE_MS`) and longer for a flapping group, never shorter
  than the `Retry-After` floor when the connection had not reached a snapshot. **Bound:** the group's next upgrade starts at most
  1 s plus the browser's scheduling after the leader's close for a stable connection. The new leader is whichever tab asks first.
- **S9, takeover keeps the "listed or marked cut" rule (#603).** Because a follower's page sees the leader's loss as a close, its
  next connection's snapshot carries `requery: true` (`Session::on_connect` after a synced connection), so the Recent page lists
  the filter window again and no closed event the gap hid is lost. The same holds for a new leader and for every follower
  that rejoins. A **first** connection of a page (no earlier synced one) does not requery, as before: the page has just listed.
  A follower that joins while the leader is synced gets the leader's open set; events that closed before the join were never
  in any snapshot (closed events are not replayed, §9 "Connect sequence"), the same as for an unshared page.
- **S10, session changes.** (a) *Another user in another tab*: another token, another group (above). (b) *A CSRF rotation*: the
  rotating tab's next connection is in a new group; tabs that still hold the old token stay in the old group and their `4401`
  rule is unchanged, because a `4401` is judged against **each tab's own** `opened_under` token. (c) *A `401` re-check*: each tab
  runs its own, through its own hooked client; nothing about it crosses the channel. (d) *Sign-out in one tab*: the tab's link
  stops, which closes its leader connection (S7: `close 1001`, the lock released, or parked for `PARK_MS`, S14) or leaves its
  follower; the other tabs lose the
  leader and reconnect, and the upgrade they make is refused (`401`, read as 1006), so by #657 the second refusal re-checks the
  session and shows the login. **No tab keeps receiving frames after the leader's real socket ended**: frames are relayed only
  from the socket's own message handler, and a tab that is not signed in (no token) never shares (S11). (e) *A server revoke*
  closes the leader's socket with `4401`, which is relayed (S7).
- **S11, fallback to one socket per tab.** A tab opens its own socket, exactly as before this amendment, when any of these holds:
  the page has no token; `navigator.locks` or `BroadcastChannel` is missing (an old browser, or a context without them); creating
  the channel or the lock request throws or is rejected; or a `join` gets no `ack` (S4). The cap of §9 then applies to those tabs
  as it always did.
- **S12, discipline.** The glue follows `EventLink`'s rules: an instance has a generation (one live instance per connection);
  every callback checks that its instance is still alive and does nothing otherwise; dropping an instance aborts its lock request,
  releases a held lock, closes its channel and its socket, removes their handlers and never runs the page's close callback; the
  page's close callback is called at most once per instance; and it is never called from inside the call that creates the
  instance (the page may drop it there). **The channel is released whichever order the browser delivers the lock's grant and the
  leader's `close` in**: a follower whose grant came first waits out `LEADER_GONE_GRACE_MS` in the mode `LeaderGone`, and the
  leader's `close`, the end of the grace period and a drop each close the channel and remove its handler (every end of a
  connection does, whatever the role).
- **S13, a leader that is alive.** A leader posts `beat` every `BEAT_INTERVAL_MS` = 5 s while it leads, and answers every `ping`
  with one `beat` at once, from its channel message handler (not from a timer). A follower that has an `ack` and hears nothing of
  its leader (a `beat`, a frame of any kind for anybody, the `ack`) for `LEADER_SILENCE_MS` = 20 s posts one `ping` (`from`: its
  id) and starts a deadline of `PING_DEADLINE_MS` = 4 s on its own monotonic clock (a value that differs from the 3 s join timer,
  so the two are told apart in tests). Any message of its leader before the deadline keeps it joined and restarts the count; only
  a `ping` with **no message of the leader at all** by the deadline treats the leader as gone: the follower closes its channel and
  hands its page one close `1001`, and the page reconnects as after any close (S8), asking for the lock again, so it leads if
  the lock is free, joins the new leader if there is one, and opens its own socket after the join timeout if the old leader still
  holds the lock while stuck (S4, S11). The follower checks every `BEAT_INTERVAL_MS` and, once it has pinged, after the deadline.
  A leader whose page is **frozen** (`freeze`) or hidden for good (`pagehide`, kept or not) steps down at once: it relays
  `close 1001`, releases the lock (no parking), closes its socket and tells its own page, which reconnects when it runs again.
  *What is detected:* a leader whose message handler does not run within the deadline: a stuck page (a long task, a debugger), a
  browser that freezes a page without telling it, a process that hangs with the lock held. *What is not:* a leader whose real
  socket is half open (the browser's own close reporting applies, as for an unshared page) and a leader that answers but has
  stopped relaying (it relays from the socket's handler, which the same thread runs). *Why a ping and not the beat alone:* the
  beat is a chained `setTimeout`, and a hidden page's timers are throttled (about once a second after 10 s hidden, and, under
  Chrome's intensive throttling for a page hidden over five minutes with no audio or WebRTC, about once a minute; whether a page
  with a live `WebSocket` is exempt is not something this design relies on, and nothing here tests it). A leader that is merely
  throttled still runs its handlers, so it answers the ping and the follower stays: no reconnect, no replay, no `requery`. The
  cost of a throttled leader is one `ping` and one `beat` per follower per about 25 s (the beat of a timer that does run is
  extra, and counts for the same thing). *The cost of a stuck leader:* its followers see no events for at most `LEADER_SILENCE_MS`
  + one check interval + `PING_DEADLINE_MS` = 29 s plus the lateness of the follower's own timers (if the follower's timer is
  throttled, the check is late, never wrong: the deadline is measured on the monotonic clock and the answer is handled in the
  message handler); the events are then in the next connection's snapshot (S9). A hostile same-origin script can make the
  leader post a `beat` per `ping` it posts; it can already make it post a replay per `join` (see the limits).
- **S14, one tab, one page after another.** A leader that is dropped (the page navigated, Recent to Live for instance, and the
  next page opens its link at once) relays `close 1001` as before but does not release the lock for `PARK_MS` = 250 ms: it parks
  the hold in the tab, and the **next connection of the same tab and group takes it over and leads without asking** (the browser
  releases a lock a little after its holder lets go, so the new page's `ifAvailable` request would find it held, join a group
  with no leader and wait out the join timeout). A hold nobody takes is released after `PARK_MS`; the follower tabs reconnect no
  sooner than the backoff's first delay (0.5 s), so the lock is free when they ask. **That assumes on-time timers in a visible tab:**
  a leader dropped in a hidden tab (its timers run about once a second, or once a minute) releases the lock at once instead of
  parking it (the page reads `document.visibilityState`; anything but `visible` releases), and in a visible tab a late timer
  only holds the lock longer than 250 ms, so a follower that asks inside that window joins nobody and falls back as after any
  unanswered join (S4). The new leader opens a new socket and
  starts a new replay model: nothing of the old connection carries over, as on an unshared page.

**Limits and residual risks.** The channel is same-origin, so it is as trusted as the page itself; a hostile script in the origin
could already open its own socket and read the session. Each `join` costs the leader one replay of at most 500 events
(about 125 KB), addressed to one follower and ignored by the others after a parse of its header; there is no per-follower
rate limit. A `Recent` to `Live` navigation in the leader tab stops and starts the link, so a follower tab sees a `close 1001`
and requeries once; the leader tab takes the lock again itself (S14) and the follower follows it. A tab that is stuck without
a `freeze` event (a long task, a debugger, a browser that freezes without telling the page) holds the lock and answers no
`ping`: its followers ping after `LEADER_SILENCE_MS` and close `PING_DEADLINE_MS` later (S13), then lead, join or open their own
socket (S11, within the cap). The residual is that window: events that arrive in it reach the followers only after their next
connection's snapshot (a snapshot has every open event, and the requery of S9 lists the closed ones), so nothing is lost, only
late by at most 29 s.
A follower's check runs on the follower's own timer: a follower page that is itself frozen checks when it thaws.

### 10. R7 (event visible within 2 s)

R7 starts when the event **happens in the camera**, and Wardenlens can only observe from its **arrival**. What this design
controls: no start debounce (an `Active` opens and broadcasts in the same engine step), a token bucket that defers instead
of dropping (so an open is never lost, but a burst beyond 10 opens per kind can be late by up to 10 s per token, which R7 does
not cover and rule 7 bounds), no sleep between `PullMessages` calls (a message that arrives between two calls waits for the
next call, a round trip of 6 to 9 ms, ADR 0002 section 4), push channels read continuously, and **a store that cannot stall
the feed**: the engine never awaits it (section 6). The in-process cost measured here is the broadcast wake (p99 154 ns
on this host, M1); the engine step is a few ordered-map operations (section 4) and the snapshot bookkeeping is a map update and a flag, **about 0.13 microseconds per input at 8,192 open events** (M6), so a **full 1,024-item intake queue costs about 0.13 ms of snapshot work in all**, far inside the 500 ms CI case below (the round-5 per-step rebuild of 540 microseconds would have cost about 0.55 s for the same backlog, which is the defect amendment #390 removes).

Budget (design values, not measurements except where marked): driver read to `Arrival` stamp 0 ms; engine step plus
broadcast under 1 ms; WebSocket write to a LAN client under 50 ms; **in-process arrival-to-client target 500 ms**, leaving 1.5 s
for the camera and the network. **Not measured and not controllable here:** the camera's own delay between detection and
notification (no spike recorded detection-to-notify latency). The acceptance test therefore has two parts: a CI test with fake
sources that asserts arrival-to-WebSocket-frame under 500 ms **with a stalling store and with a failing store** (W1, W2) and
with a full 1,024-item intake queue; and a live check by the adapter tickets that logs notify-minus-detect against a walk in
front of a real camera. A camera that exceeds 1.5 s on its own fails R7 for a reason this ADR cannot fix (open risk 1).

R7 does not depend on the store's lock: the engine never awaits it (section 6), the writer's batches hold it for a median of
9 ms and a prune statement for a median of 2.6 to 5.0 ms (p99 10.5 to 16.3 ms, a tail that grows with the pages it dirties,
section 8 rule 3), and none of that, nor the commit's fsync tail or a WAL checkpoint, is on the path from arrival to the
WebSocket. The one lock on that path is the open-set mutex, held for a step's transitions and for a subscriber's rebuild (about
120 microseconds, section 2), never across an await. Credential re-validation is off the send path with a timeout, and a failed
check never closes a socket before the third failed period (section 9), so a stalled index cannot end the feed within R7's
horizon (W1, W2).

### 11. Config keys (`[events]`, whole seconds like the rest of the file)

| key | default | bounds |
|---|---|---|
| `events.hold_secs` | 5 | 0 to 60 |
| `events.max_open_secs` | 600 | **60** to 3,600 |
| `events.max_rows_per_camera` | 20,000 | 100 to 200,000 |
| `api.event_ws_max_connections` | 16 | 1 to 64 (and the joint sum of section 9 at most 128) |
| `api.event_ws_per_principal` | `min(4, api.event_ws_max_connections)` | 1 to 16; **a value above `api.event_ws_max_connections` is refused at config load** (the error names both keys and values) |

Unknown keys are refused, as everywhere. The defaults are generic and the engine takes them as a value (ARCH-7); nothing
depends on the camera count or models. The constants in sections 4, 6, 8 and 9 (tick, bucket, pending queue, write-queue sizes, global backstop, per-principal cap,
timeouts) are not configurable in v1.

### 12. REST (`wardenlens-api`; details belong to the API ticket)

> Amended by ADR 0017 (#813): the list parameter `show`, and `POST /api/v1/events/{id}/verdict` (ADR 0017 section 8).

`GET /api/v1/events` follows `/recordings` (`wardenlens-api/src/recordings.rs`): `camera` (optional), `kind` (optional, one
value), `from`/`to` (RFC 3339, `from > to` is 400; selects events overlapping `[from, to)`; an open event overlaps everything
after its start; `from == to` is accepted and selects the events that span that instant, `started_at < t <= ended_at`, section 8
"List query", where `/recordings` answers an empty list), `limit` (default 100, 0 or more than 1,000 is 400, never clamped),
`cursor` (opaque, 256 bytes at most),
response `{ "events": [...], "next_cursor": ... }`. `GET /api/v1/events/{id}`: 404 if unknown. Read-only; no mutating event
route in this epic. The routes are in the committed OpenAPI snapshot (`docs/openapi.json`, #280), **and that includes `GET /api/v1/events/ws`**: the
upgrade route is documented in `docs/openapi.json` as a `get` operation under `/api/v1/events/ws` (its authentication and the
`101`, `401`, `403`, `429` and `503` responses of section 9), **with its frames described only by the schema file**, the
committed JSON Schema `crates/wardenlens-api/events-ws.schema.json` of section 9 with its test, because OpenAPI 3.1 does not
describe WebSocket frames. This is what lets **ADR 0010 section 7 check 1** pass for the `Ws` op (`paths[path][method]` exists,
`GET`, path under `/api/v1/`); the frames are validated against the schema file (check 7, ruling R4), never against OpenAPI. The WebSocket upgrade route is **not** part of any other socket's contract.

The camera resource (`GET /api/v1/cameras` and `/{id}`) says in `event_source` (`configured` or `none`, #780) whether `serve`
built a `SignalSource` for the camera at start-up, so a client can explain a camera that never has events. It is the outcome of
that decision, carried on the `Camera`, not a second look at the catalogue, and it says nothing about the source's health.

## Measurements

All on this host, synthetic data only, in directories made with `mktemp -d` (under the session scratchpad, except M5, which needs a real disk and used `/var/tmp`
because the scratchpad is tmpfs) and **removed afterwards**; nothing contacted a camera, the NVR, docker or port 8080; no package was installed (cargo ran `--offline` on
the registry cache that already existed). The sources are in the appendix so each measurement can be re-run.

**M1. Broadcast latency and lag semantics** (what R7 and section 9 rest on). Appendix A. `tokio = "=1.54.1"` (`rt`, `sync`,
`time`, `macros`), `cargo run --offline --release` in a scratch project: 10,000 messages of `(u64, Instant)` through
`broadcast::channel(256)`, one receiver on a current-thread runtime, a `yield_now` between sends:

```
latency n=10000 p50=128ns p99=154ns max=937875ns
first recv: Err(Lagged(6))        # capacity 4, 10 sends, no recv before
second recv: Ok(6)
third recv: Ok(7)
send with no receivers: Err(SendError(1))
```

(An earlier run on the same host gave p99 209 ns and max 4.66 ms: the maximum is a one-off wake outlier that varies between
runs, not investigated. Both are far under the 500 ms in-process target.) One host, one thread: it shows the broadcast is not
a latency risk; it is not a benchmark. The lag line is what the `resync` rule uses.

**M2. Engine rules.** Appendix B, a std-only prototype of section 4 rules 1 to 8 (no I/O, about 340 lines) plus, since amendment #390, a model of the service's open-set publication (section 6, about 70 lines),
`rustc --edition 2021 -O engine.rs && ./engine` (scenarios) and `./engine fuzz` (random sequences). It asserts scenarios S1 to
S14, S15, A1 to A4, R1, G1, B1 and S3d, **and runs every phase-independent scenario (25 of them) under five tick schedules**
(no ticks, then a tick every 1, 7, 250 and 997 ms) comparing the normalised output. Output of the round-5 run (the 25 "phase
independent" lines are summarised):

```
S3c: a latched source's repeated Active does not reopen: ok
A1: deferred open started at its original arrival, max_open from it (closed at 601,000), at every tick phase
A2: hold 0 queues two pending entries and opens two events (no merge)
R1: 7 records, equal at every tick phase
S3d: coinciding hold and max_open deadlines close as stopped, no latch, the next Active opens
S15: end time saturates at the largest UnixMs (4102444799999), no overflow
B1: exactly 2 opened at once after a 60 s idle, the third at its token time
G1: 7 opened by 100,600: the long gap lost no tokens
A2b: pending flap merges inside the hold, a later Active is a new activity
A3: Lost on a pending open is source_lost; A3b: Lost inside a recorded stop is a no-op (stopped)
A4: one step emitted 1664 transitions for 208 keys (8 per key; bound 8 x keys + 8)
S10/S13: 10 opened at once, 11th deferred until a token returned at 10,000 ms, original start kept, person unaffected
S8 late input is treated as arriving at the last mono: ok
S8b late Inactive holds from the last mono: ok
S9 mono near u64::MAX saturates, closes, does not panic: ok
S14 shutdown closes as restart: ok
(25 lines "<scenario>: phase independent (periods none/1/7/250/997)": S1, S1b, S2, S3, S3b, S4, S4b, S4c, S5, S5b, S6, S7,
 S12, S10/S13, S3c, A1, A2, A2b, A3, A3b, R1, G1, S3d, B1, S15)
```

**Random-sequence phase check.** `./engine fuzz` generates 3,000 seeded sequences (burst 1 to 10 with 1 to 3 most
common, hold 0/1/5 s, `max_open` 30/60/600 s, two cameras, two kinds, two sources, gaps from milliseconds to 150 s, `Lost`
included) and runs each with no ticks and with ticks every 7, 250, 997, 3,001 and 150,000 ms at **two phases each**
(30,000 tick-schedule runs), requiring the normalised output to equal the no-tick run, and checking the per-key invariants
(at most one open event, no overlap, `ended >= started`, `ended - started <= max_open`, sources never shrink, every `Opened`
`Closed`). Since amendment #390 each of those runs (and a no-tick run per sequence: 33,000 in all) also drives the service model
with a subscriber before every transition, **checks each snapshot against the log folded to its own `seq`, and re-checks every
subscriber against the engine's open set after every later step that changed anything** (round 2: not only at the end). Result:

```
fuzz: 3000 random sequences, 30000 tick-schedule runs (periods 7/250/997/3001/150000 ms at two phases each), all equal to the no-tick run; invariants held
fuzz (service, whole-step lock + lazy snapshot): 33000 runs, 1224038 subscribers, every snapshot plus its later events equals the engine's open set
```

**W13, the mid-step subscribe (amendment #390).** `./engine` also runs scenario W13 in four modes and asserts the outcome of each
(violation lists are capped at 50, so `50 violation(s)` means at least 50):

```
W13 New: 12 subscribers (0 served mid-step), 0 violations
W13 Old: 12 subscribers (12 served mid-step), 18 violations e.g. subscriber 1: snapshot at seq 1 [] != the log folded to its seq [('a', 1, 1, 1700000000000)]
W13 NewNoDirty: 12 subscribers (0 served mid-step), 16 violations e.g. subscriber 2: snapshot at seq 2 [('a', 1, 1, 1700000000000)] != the log folded to its seq [('a', 1, 1, 1700000000000), ('a', 2, 1, 1700000000000)]
W13 NewNoDirtyOnUpdate: 12 subscribers (0 served mid-step), 4 violations e.g. subscriber 6: snapshot at seq 4 [('a', 1, 1, 1700000000000)] != the log folded to its seq [('a', 1, 3, 1700000000000)]
W13 all scenarios: 125 runs (25 scenarios x 5 tick schedules), 1796 subscribers, every snapshot plus its later events equals the engine's open set
S10/S13 with the round-5 design: 50 violation(s)
```

`New` is the amended design (whole-step lock, dirty flag, lazy rebuild). `Old` is the round-5 design (a lock per transition, one
snapshot swap per step): it fails W13 (a subscriber's snapshot is stale against its own `seq`), the S10/S13 scenario and, in the
fuzz, from seed 1 on, as a check on the check must. `NewNoDirty` and `NewNoDirtyOnUpdate` are mutants of the new design in
which the dirty flag is never set again after the first rebuild, or is not set by an `Updated` (W13 has an `Updated`: source B
joins motion at 3 ms); both fail W13 and the fuzz from seed 1 (a snapshot that misses an `Updated` is only visible against its
own `seq` or after the step, not in the final state, which is why the per-step and own-`seq` checks exist). The
model is single-threaded: a subscriber's `try_lock` fails while the step's guard is held (it would block) and the subscriber is
then served the moment the step ends; it shows the ordering argument, not a data-race test, which the implementing ticket
adds on the real mutex (W13's threaded variant: an engine thread and a subscriber thread looping on the real mutex, the same checks).

**It fails on the round-3 engine, as a check must:** the round-3 prototype (bucket refilled at the processing instant, a full
bucket anchored at that instant) with the same generator stopped at `assertion `left == right` failed: seed 987 (burst 1, hold 0, max 600000) differs at tick period 7 first 7`, and the reviewer's minimal case R1 differed at
a tick period of 1 ms. The round-4 engine evaluates every deadline at its own instant and anchors token times; both pass.

Mutation check (TEST-8), each mutant applied to the prototype and run; every one failed an assertion in the scenarios or the
fuzz: dropping the expire-before-apply pass (S3b / phase table); letting a hold ignore the `max_open` deadline (S3b); no clamp
of a stale mono (S8b); dropping the latch (S3c); letting `Lost` act during a hold (S4c); never opening a deferred event or
always opening without a token (S10/S13); opening a deferred event with the expiry instant as its start mono (A1); `Lost` on
a pending open recorded as `stopped` (A3); a pending flap that ignores the hold (A scenarios); and, new in round 4: taking a
deferred token at the processing instant instead of its own (R1, fuzz); a full bucket that keeps its old anchor (B1: idle time
earns credit); ignoring the hold deadline when picking the next deadline (scenarios and fuzz); the next token due at the
anchor instead of the anchor plus 10 s (scenarios); the deadline type missing from the order (a panic in S3d and the fuzz); and, new in round 5, an end time that is not saturated at the
largest `UnixMs` (S15).
The prototype is **not** the implementation and does not exercise the writer queue, `touch`, the sweep or the store (W1 to
W12 are for the implementing ticket's tests), nor the deadline index (it scans keys and evaluates each key's deadlines in
order); it shows the rules are consistent, terminating and independent of tick phase on these sequences.

**M3. Schema and queries.** Appendix C, Python `sqlite3` (SQLite 3.46.1), in-memory, the DDL of section 8 and a minimal
`segments` table with its `segments_camera_start` index. Output (abridged to the facts section 8 uses):

```
kind 9, sources 0, ended w/o reason, ended < started, duration 2 h, end_reason 6, updated < started: all rejected by CHECK
end_reason 5: accepted
open (1,1,None,0) -> updated (merge) (3,1,None,1000) -> closed (3,0,1,5000)
stale Opened/Updated after close -> (3,0,1,5000)   second close -> (3,0,1,5000)   [unchanged]
backward-step apply: updated_at - started_at = 0   (MAX clamps; no CHECK failure)
abandoned then real close: reason 5   (the real close is refused)
cap plan: SEARCH events USING INDEX events_camera_start (camera_id=?)
cap 100: flooding camera trimmed by 400; remaining [('cam-x', 100), ('cam-y', 5)]   (quiet camera untouched)
cameras with rows plan: SCAN events USING COVERING INDEX events_camera_start
rule 1 removed 1   left [('cam-a',closed) x2, ('cam-a',open), ('cam-b',closed)]  (the open event and a camera without segments survive)
backstop 300: remaining [('cam-x', 250), ('cam-y', 50)]   (the largest camera paid; the small one kept all 50)
overlap list plan: SEARCH events USING INDEX events_camera_start (camera_id=? AND started_at_ms>? AND started_at_ms<?)
sweep plan: SCAN events USING INDEX events_open
```

The prune statements are bounded by `LIMIT` in production (section 8); the probe's rule 1 statement omits it for brevity.
The real index crate uses `rusqlite` (ADR 0005 section 4), possibly a different SQLite build; the implementing ticket re-runs
the plan check there. The earlier age-rule probe was removed with the rule. Prune at 1,000,000 rows is measured in M5.

**M4. Facts read from the tree** (no command output worth quoting): `Cargo.lock` has `sha1 0.11.0` only; `tungstenite`,
`tokio-tungstenite`, `utf-8` and `data-encoding` are absent from the lock and from `~/.cargo/registry/src`; the
`axum-0.8.9` `ws` feature and its `sha1 = "0.10"` requirement; `hyper-util 0.1.21` has `serve_connection_with_upgrades`;
`wardenlens-cli::wiring::http` uses `serve_connection` and `GracefulShutdown::watch`; `migrate.rs` lists migrations 1 to 4;
`wardenlens-index` has no tokio dependency and the cli wraps one shared `Index` (`SharedIndex`); `catalogue::EventKind` is
`#[non_exhaustive]` and has no `ALL`.

**M5. Backstop prune and writer throughput at scale.** Appendix D, Python `sqlite3` (SQLite 3.46.1), a **file** database on
the root ext4 filesystem (an SSD: `rotational` = 0; not `/tmp`, which is tmpfs and would make fsync free) in a `mktemp -d`
directory under `/var/tmp`, removed afterwards; `journal_mode=WAL`, `synchronous=FULL`; the DDL of section 8 with the counts
table and triggers; synthetic rows only, **loaded in time order across the cameras** (the production layout: rows of all
cameras interleave by start time; the round-4 probe loaded camera by camera, which flattered the delete): **1,049,138 rows
over 1,024 cameras** (one camera at its 20,000 cap, the others 1,006), then 7,020 more from the writer test, 1,056,158 in all.
`python3 -I bench.py <dir> 250 <wal_autocheckpoint>`; **five runs: three with `wal_autocheckpoint=0` (no automatic
checkpoint) and two with the SQLite default of 1,000 pages**, each followed by timing a `PRAGMA wal_checkpoint(PASSIVE)`
separately. Output of one run with the checkpoint off:

```
sqlite 3.46.1 | journal_mode=WAL synchronous=FULL wal_autocheckpoint=0 | file DB on a real disk (ext4)
loaded 1049138 rows over 1024 cameras (camera 0 has 20000, the others 1006) in 9.6 s; db 0 MB
after load: PASSIVE checkpoint 305 ms (busy=0, wal pages=24751, checkpointed=24751)
plan:  SCAN events USING COVERING INDEX events_camera_start
A  counts by GROUP BY over the covering index (no ended filter): median 88.2 ms (n=5)
plan:  SCAN events USING INDEX events_camera_start
A2 same with the ended filter (the round-3 shape): median 1808.3 ms (n=3)
A3 SELECT COUNT(*) FROM events: median 7.4 ms (n=5)
B  counts from the maintained table (all cameras): median 0.4 ms (n=5)
B2 total from the maintained table: median 0.0 ms (n=5)
upsert conflict branch leaves the count alone: 1007 -> 1007
writer, one transaction per apply (synchronous=FULL): 1442 applies/s
writer, batches of 256 per transaction (synchronous=FULL): 26549 applies/s
  lock hold per 256-entry batch (BEGIN..COMMIT): median 9.3 ms, p99 11.5 ms, max 13.3 ms (n=20)
after writer test: PASSIVE checkpoint 34 ms (busy=0, wal pages=8352, checkpointed=8352)
writer, batches of 32: 16302 applies/s
plan: total 1056158 -> backstop 1000000: delete 56158 rows from 1024 cameras (93.6 ms in memory); largest cut 19030
delete plan: ['SEARCH events USING INTEGER PRIMARY KEY (rowid=?)', 'LIST SUBQUERY 1', 'SEARCH events USING INDEX events_camera_start (camera_id=?)']
deleted 56158 rows in 1100 statements, 4.40 s => 12771 rows/s; per statement (250 rows, incl. commit with synchronous=FULL and the count trigger): median 3.3 ms, p99 15.4 ms, max 126.1 ms
after the backstop run: PASSIVE checkpoint 77 ms (busy=0, wal pages=82528, checkpointed=82528)
  split: DELETE execution median 0.4 p99 1.4 max 4.2 ms; COMMIT (fsync) median 2.8 p99 14.1 max 122.8 ms
  fsync floor (1-row commit, same disk): median 0.5 p99 3.3 max 18.0 ms
counts after: (1024, 1000000) | events: 1000000
largest cameras after: [('cam-0448', 977), ('cam-0449', 977), ('cam-0450', 977)]
```

All five runs (A / A2: count by scan without / with the ended filter; per-apply and batched writer rates; lock hold of a
256-entry batch; the 56,158-row backstop run with 250-row statements; the same split into the `DELETE` execution and the
`COMMIT`; a one-row commit as the fsync floor; the passive checkpoint's own cost):

| | checkpoint off (3 runs) | default auto-checkpoint (2 runs) |
|---|---|---|
| A, count by scan, no filter | 68 to 88 ms | 76 to 88 ms |
| A2, with the ended filter | 1,749 to 1,858 ms | 1,808 to 1,858 ms |
| maintained counts table | 0.4 ms | 0.4 ms |
| writer, one transaction per apply | 567, 1,442, 1,546 applies/s | 594, 1,172 applies/s |
| writer, batches of 256 | 24,860 to 26,549 applies/s | 15,243 to 16,606 applies/s |
| lock hold per 256-entry batch | median 8.9 to 9.3, p99 11.5 to 17.4, max 13.3 to 21.0 ms | median 9.5 to 9.6, p99 32.7 to 33.4, max 33.9 to 39.0 ms |
| backstop run, rows/s | 9,725 to 12,771 | 15,033 to 15,602 |
| per 250-row statement, whole | median 3.3 to 5.0, p99 11.7 to 16.3, max 54.0 / 103.9 / 126.1 ms | median 2.6, p99 10.5 to 13.0, max 42.6 to 44.8 ms |
| of which the `DELETE` execution | median 0.4 to 0.5, p99 0.9 to 2.1, **max 4.2 to 7.2 ms** | median 0.4, p99 0.6 to 0.8, max 4.6 ms |
| of which the `COMMIT` (fsync) | median 2.8 to 4.6, p99 10.6 to 15.8, max 53.6 to 122.8 ms | median 2.1 to 2.2, p99 9.9 to 12.0, max 42.2 to 44.4 ms |
| fsync floor, a one-row commit | median 0.5, p99 3.3 to 3.6, max 14.1 to 37.7 ms | median 0.5, p99 3.4 to 3.5, max 40.2 to 40.7 ms |
| `PASSIVE` checkpoint: after the load / after the writer test / after the backstop run | 296 to 318 ms (24,751 pages) / 34 to 51 ms (8,352) / 77 to 82 ms (82,528 pages = 330 MB) | 0 ms / 9 to 15 ms (345) / 3 to 5 ms (281) |

What it shows. Counting by scan is too slow to hold a lock (68 to 88 ms, and 1.7 to 1.9 s with the filter: the time-ordered
layout makes the filtered scan far worse than the camera-ordered round-4 load, 150 to 180 ms) and the maintained table is not
(0.4 ms). One transaction per apply (567 to 1,546/s) straddles the 819/s flood rate; batches of 256 (15,000 to 26,500/s) do
not. A backstop run clears 56,158 rows at 9,700 to 15,600 rows/s, at least 11 times the flood rate. **The `DELETE`'s execution
is short (maximum 4.2 to 7.2 ms) and the rest of a statement is its `COMMIT`**, whose time **grows with the pages the statement
dirties**: a 250-row delete commit appends about 509 WAL pages (2.04 per row), against 6 for a one-row insert (M7), so the
tail of a prune statement is its **own work and not a cost every writer pays**. The round-5 reading of this table ("the commit's
tail follows the disk's fsync tail, a one-row commit reaches the same size") is **withdrawn**: a one-row commit writes a
handful of pages (6 for an event insert, M7), a 250-row delete commit about 509. **The checkpoint-off runs were worse, not equal**: whole-statement median 3.3 to 5.0 ms
against 2.6, maxima of 54, 104 and 126 ms against 43 and 45, `COMMIT` median 2.8 to 4.6 ms against 2.1 to 2.2, and the WAL
grew to 330 MB. With the checkpoint on, writer batches have a p99 of about 33 ms against 12 to 17 ms, and a later passive
checkpoint of the unchecked WAL takes 77 to 97 ms. **The lock-hold target is therefore stated on the whole statement as
p99 at most 50 ms (measured 10.5 to 16.3 ms), with the maximum (43 to 126 ms) reported as an unbounded tail** (section 8
rule 3). Limits: one host and one disk, a single writer connection, no concurrent recorder load (open risk 6), five runs; the
104 and 126 ms maxima were not investigated further; the Python water-filling plan took about 94 to 101 ms (in-memory,
outside the lock; microseconds expected in Rust, not measured). The runs deleted exactly the planned 56,158 rows (counts after:
1,000,000), so the corrected stop condition of appendix D (amendment #390) does not change them; they were not re-run.

**M6. The snapshot path at 8,192 open events** (amendment #390). Appendix E, std only: `rustc --edition 2021 -O snap.rs &&
./snap` in a `mktemp -d` scratch directory, 4 cores, one thread, synthetic events (id, 9-byte camera string, kind, sources,
three more small fields) in a `BTreeMap`. Output of the recorded run:

```
A round-5 rebuild per step, Arc<[Event]> deep clone: median 540.51 us, p99 672.65 us, max 841.77 us (n=2000)
B per input, new design (map update + dirty flag): median 0.13 us, p99 0.18 us, max 15.07 us (n=100000)
C subscribe after a change, Arc<[Arc<Event>]> pointer rebuild: median 118.50 us, p99 158.48 us, max 178.28 us (n=2000)
D subscribe, nothing changed (Arc clone): median 0.04 us, p99 0.04 us, max 4.15 us (n=100000)
E subscribe after a change, Arc<[Event]> deep clone: median 530.34 us, p99 645.25 us, max 767.61 us (n=2000)
```

It shows the per-input cost of the chosen design: **0.13 microseconds** (B; the round-5 design paid A, 540 microseconds, on every
step: at the worst-case change rate, 819 events a second each opening and closing, that is 1,638 steps a second and about 0.9 of a core, the round-5 finding's 85 percent), the rebuild
moved into `subscribe` (C, 118 microseconds, once per subscriber after a change), and pointer elements (C) are 4.5 times
cheaper than deep clones (E) for the same lazy design, which is why the snapshot is `Arc<[Arc<Event>]>`. It is one host and one
thread, a microbenchmark of the data structure only: it excludes the broadcast, the write-queue submit and the lock's
contention, and the max of B (15 microseconds) is a one-off.

**M7. WAL pages per commit** (amendment #390). Appendix F, `python3 -I walpages.py <dir>`, Python `sqlite3` 3.46.1, a file
database in a `mktemp -d` scratch directory, the DDL of section 8 with the counts table and triggers, 300,000 synthetic rows
loaded in time order over 1,024 cameras, `synchronous=FULL`, auto-checkpoint off so every appended page is counted (the WAL
file's growth divided by page size plus frame header):

```
page size 4096; WAL pages per commit: one-row insert median 6 (min 6, max 9); 250-row delete median 509 (min 507, max 511) = 2.04 per row; one-row delete median 4
```

The 250-row delete commit writes about 85 times the pages of a one-row insert, which is why its commit tail is its own work.

## Downstream tickets

Epic #17 is not planned yet; this table is the input for `/plan-epic #17`. Where a ticket and this ADR disagree, this ADR
wins (ADR 0004 convention). Each row's tests include the TEST-9/P6 items named above. **Every events-engine task filed from this table (the core `events` module, the index methods, the events service, the cli ports, the API `/events` routes) carries `Blocked by: #390`** (amendment #390); the adapter rows do not depend on it.

| task (new ticket) | what this ADR fixes for it |
|---|---|
| core `events` module | types, `EndReason`, `Engine` with `EnginePolicy`, the section 4 rules and the S/P scenario table as tests, the property test, the ports of section 2; catalogue `EventKind::Animal`, `EventKind::ALL`, `event_code()`/`from_event_code()` as an exhaustive `match` **in core** (the defining crate is not bound by `non_exhaustive`; `ClientDisconnect` has no code) and a table test over `ALL` that code, `as_str` and the CHECK range agree (TEST-9); `[events]` config keys with bounds (section 11) |
| index: `events` migration and **synchronous** methods | the DDL, CHECKs, `event_counts` table and triggers, and upsert of section 8 (and a test that the counts equal `GROUP BY` after random operations; the start-up per-camera count repair as an explicit method called by `serve` before the recorders, storage, writer and auth refresher spawn, in one `BEGIN IMMEDIATE` transaction, never from `Index::open` (tests: opening the index as the CLI does leaves `event_counts` untouched; the repair on `SQLITE_BUSY` logs a warning and returns, section 8); `recover_open` and the sweep in 250-row statements; scenario W9), kind/source/reason code mapping through core's `event_code()`, sync `apply`/`touch`/`recover_open`/`sweep_orphans`/`prune`/`list`/`get`/`next_id` (from `sqlite_sequence`), the three prune rules with one lock acquisition per statement, plan re-check on `rusqlite`; a read-only open of an older index reports `NeedsMigration` as for migration 4. No tokio in the index crate |
| cli `SharedIndex` event ports | the async `EventStore` and `EventLister` implementations: `spawn_blocking` around the shared `Mutex<Index>` (section 6) |
| events service crate | the two tasks and the write queue of section 6 (sizes: intake 1,024 / write soft 8,192 / write hard 65,536 / broadcast 4,096; batching of 256 or 50 ms; coalescing, retry policy, monotonic upsert use, sweep, touch, prune cadence), `recover_open` at start-up, counters and the `latched` health report, `EventFeed`/`EventSubscribe` with the **whole-step** open-set lock and the dirty-flag lazy snapshot (`Arc<[Arc<Event>]>`, sections 2 and 6); tests W1 to W8 and W13; **measures the open-set hold of the pathological 65,544-transition step and the wait of a `subscribe` issued inside it** (section 2 "Worst cases") |
| ONVIF PullPoint source | `SignalSource` for ONVIF per ADR 0002 section 4 (PT5S, host-only pull-point address check) and the section 7 mapping; no sleep between polls; change-detection reset at `Lost` and `Connected` |
| Baichuan source (`wardenlens-baichuan`) | login plus MSG 31/33 per ADR 0002 section 2, written independently (no neolink code), the section 7 mapping with change detection **reset on reconnect** (the first push after `Connected` re-emits the current level); person/vehicle/animal marked unobserved until #78 |
| Dahua source (`wardenlens-dahua`) | CGI attach long-poll, digest auth, TCP keepalive and read-idle timeout (heartbeat not honoured), the section 7 mapping |
| API: `/events` and `/events/ws` | sections 9 and 12; axum `ws` (after owner approval); `serve_connection_with_upgrades`; explicit permit hand-off; self-observed shutdown; the limits table; tests: 16 sockets plus one stuck across graceful shutdown, lag to `resync`, revalidation close 4401, **the 1011 close at the third failed period (`L + 90` to `L + 95 s` per socket, W1), the single outstanding re-validation per socket and the one 16-permit lookup semaphore for every form-A credential lookup (REST and upgrade) with the outstanding-lookup count at most 16 (W1, amendment #490: re-validations take the authenticated share), the `503` of a credential lookup at its one 2 s deadline when no permit or answer arrives (amendment #408)**, the per-principal cap above the global cap refused at config load (and the `min(4, max)` default accepted for every global cap from 1 to 64), no credentials in the URL, `Origin` check once sessions exist, per-principal cap, an inbound frame over 125 bytes (1009), a data frame (1008), `max_write_buffer_size` with a peer that never reads |
| cli wiring | sources per camera from the registry (ARCH-7), start the service, `api.event_ws_max_connections` and `api.event_ws_per_principal`, config validation |
| R7 verification | the two-part acceptance test of section 10, with a stalling and a failing store |

## Consequences

- Easier: one tested state machine for every channel and for the Phase 3 GPU signals; deterministic tests (time is an input
  and no rule depends on tick phase); thin adapters that cannot disagree about timing; live events and a consistent snapshot
  from one socket; the feed cannot be stalled by the database; storage and the feed are bounded by the registry (keys) and
  by constants, not by the device; one camera cannot evict another's history, except under the global backstop, where the largest camera pays first.
- Harder / accepted:
  - Two clocks in every input; adapters must stamp both at read time and reset their change detection on reconnect.
  - A new crate (`wardenlens-events`), two new adapter crates and a new WebSocket dependency chain.
  - The accept loop changes (`serve_connection_with_upgrades`, permit hand-off) and gains long-lived connections that the
    graceful-shutdown path does not see by itself.
  - A truncated event is not a fact about the activity; the latch deliberately under-reports a very long continuous activity
    of one source (and says so in health).
  - `updated_at` heartbeats mean a crash loses up to 30 s of end-time accuracy.
  - Events can outlive their video by up to five minutes (rule 1) and, for a camera with no segments, until the row cap.
  - Broadcast-before-store means a 404 for a just-announced id is possible for milliseconds, or longer while the store is down.
  - A burst of more than 10 opens of one kind per camera is delayed to 6 per minute; the rate limit defers and never discards an open (the write queue is the only place an event can be lost, section 6).
  - The `SignalSource` name differs from the ticket's `EventSource`; the catalogue's `EventSource` stays the channel type.

## Open risks and follow-ups

1. **Camera-side latency is unmeasured** (section 10). R7 is claimed for the part Wardenlens controls; the adapter tickets'
   live check decides whether a given camera meets it.
2. **Unobserved signals.** Baichuan AI types (#78), ONVIF `Changed` transitions, and the Tapo intrusion/line-cross/tamper
   topics were never triggered (ADR 0002 open risks 1 and 2). The mapping is documented, not verified; adapter tests use
   recorded fixtures only for what was observed and mark the rest.
3. **The 5 s hold is a default, not a measured optimum.** It should be tuned with real traffic; the scenario table holds for
   any value in 0 to 60 s.
4. **Latch vs long activity**: a 40 minute continuous activity from one source is reported as its first 10 minutes. If that
   proves wrong, the alternative is re-opening with a `continued_from` link, at the cost of a schema column and of phantom
   events when a `Stop` is lost; not decided here.
5. **No initial state after a reconnect on Dahua** (and possibly Baichuan): the driver reset makes Baichuan re-emit a level
   it receives, but a channel that sends nothing on reconnect loses activity already in progress until its next edge.
6. **Lock contention on the shared `Mutex<Index>`, and the checkpoint policy.** The writer adds a batch transaction of up to 256
   entries (lock held a median of 9 ms), a touch per 30 s, a sweep per 60 s and prune statements per 300 s to a lock the
   recorders, the storage task and the credential lookups already use. The target is stated on the **whole statement, `BEGIN` to
`COMMIT`: p99 at most 50 ms (measured 10.5 to 16.3 ms)**, with the **maximum (43 to 126 ms) reported as an unbounded tail that
grows with the pages dirtied, about 2 per row** (section 8 rule 3, M5, M7); the commit's tail is the statement's own work, not a
cost every writer pays, and the checkpoint-off runs were worse, not equal (amendment #390). M5 measured no concurrent recorder load, so the implementing ticket measures recorder insert
   latency with the writer running and, if needed, **lowers the prune `LIMIT`** (fewer pages per commit) or moves events to a
   second connection. **The checkpoint policy is owned by
   ADR 0005 and the index ticket**, not decided here; this ADR proposes the shape: **`PASSIVE` checkpoints driven from the
   storage loop, off the hot path** (for example every 30 to 60 s, and after a prune run), with `wal_autocheckpoint` raised or
   off on the shared connection, because the default auto-checkpoint put the checkpoint inside the committing writer's
   transaction (writer batches p99 about 33 ms against 12 to 17 ms) and an unchecked WAL grew to 330 MB under the backstop run.
7. **Prune at 1,000,000 rows** is measured for the backstop delete (M5) but not for the per-camera cap pass at that size
   with all 1,024 cameras over their cap (it is the same statement per camera, so expected to behave alike); the counts table
   can drift if a trigger is ever bypassed (the saturating trigger, a per-camera repair at start-up and a test cover it).
8. **The WebSocket dependency chain and its licence/advisory status are unmeasured** (M4, Owner actions).
9. **Event ids are only meaningful within a database and a boot**: restoring an old index backup reuses ids, and an unstored
   `Opened` may reuse an id after a restart. Clients must key on `epoch` and refetch on reconnect (section 9).
10. **Hard ceiling of the write queue** (65,536 entries): at `MAX_CAMERAS` and the worst-case close rate it fills in about 80 s
    of a dead store (about 21 min at 64 cameras; days at a realistic rate; the soft limit of 8,192 fills in 10 s at `MAX_CAMERAS`). A dropped `Closed` leaves the row to the sweep
    (`abandoned`), and a dropped `Closed` whose `Opened` was also dropped loses the event entirely (section 6). Counted and
    raised as a health error.
11. **Row bound at scale.** The per-camera cap alone is 20.48 million rows at `MAX_CAMERAS`; the 1,000,000-row backstop (section
    8 rule 3) bounds it at about 200 MB, at the price that a site where every camera is large loses the oldest rows of the
    largest first. The backstop run is measured at that size (M5, 9,700 to 15,600 rows/s).
12. **Credential lookups share the index lock (until ADR 0009 section 7 lands).** `TokenStore` reads go through the same
    `Mutex<Index>` as the writer, so a stalled store also stalls authentication and re-validation. Section 9 keeps the feed
    alive meanwhile (no close before the third failed period, then 1011 at `L + 90` to `L + 95 s` after each socket's last
    successful check, about 60 to 95 s after the stall), but new connections and revocations wait on the store (a request waits for one of the 16 lookup permits inside its 2 s deadline and answers `503` only when the deadline passes; the
    outstanding blocking lookups stay at most 16, re-validations included, because they take the authenticated share of the same
    permits, #490; that guarantee covers **unauthenticated** floods, an authenticated flood can take all 16 and is accepted without a cap per principal: ADR 0009 open risk 11 names the effects and the remedy). The durable fix is ADR 0009 section
    7's in-memory principal and revocation snapshot; with it, **a revocation takes up to 300 s for new requests and up to about
    390 s for an open socket (closed with 1011, not 4401) while the refresher is stalled** (ADR 0009 section 7 rule 4 and its
    open risk 7 give the 300 s; the three failed periods add at most 90 s), and a store stall fails re-validation only once the
    snapshot is more than 300 s stale. **Accepted risk:** a revoked token keeps its socket for that long: up to about 95 s
    with the shared-lock lookup (form A, whose 1011 ends the socket), up to about 390 s with the snapshot (form B).

## Owner actions

None are needed to merge this ADR. The one new dependency decision the **API `/events/ws` ticket** needed, **axum's `ws` feature, was approved on 2026-11-29**;
nothing was installed or downloaded here, so the implementing agent still runs the checks below:

1. **Axum's `ws` feature: approved by the owner on 2026-11-29** (recorded by amendment #390; the approval covers this ADR's event socket and the live-video socket of ADR 0008). It adds `tokio-tungstenite` 0.29 and `tungstenite`, plus `sha1` 0.10 beside the workspace's
   0.11, and likely `utf-8`, `data-encoding`/`base64` pieces. The implementing agent runs `cargo fetch` and `cargo deny check`
   (they need the crates.io index, so they cannot run in this offline spike), records the unique-crate delta and licences in
   its PR as ADR 0004 section 10 did for the others, and stops if a licence is not on the `deny.toml` allow list. The
   alternative, a hand-written RFC 6455 codec over hyper's upgrade, is rejected as a security-sensitive parser nobody needs
   to own (masking, fragmentation, length limits).
2. **No tool is needed for the gate**: this ADR adds no wasm, no `wasm-bindgen-cli` and no Chrome dependency.

## Review history (finding to section)

**Round 1** (e6b1a28, verifiers failed it): the engine awaited the store, the row cap was global, hold/latch/`Lost` rules
contradicted each other, the `updated_at` CHECK broke on a backward step, the bucket dropped events, expiry depended on tick
phase, the WebSocket was generic, and the async ports sat in the sync index crate. All addressed in round 2.

**Round 2** (96fc336; reviewer PASS, security PASS, adversary BROKEN):

| finding | section |
|---|---|
| engine awaits the store; write queue, monotonic upsert, sweep | 6, 8 |
| `updated_at >= started_at` CHECK vs a backward step | 3, 8 (`MAX`), W5 |
| max during a hold, latch only for active sources, `Lost` in a hold | 4 rules 4 to 6, S3b, S4c |
| latch per source; bucket per (camera, kind), deferred open | 4 rules 5, 7, S3, S3c, S10, S13 |
| tick-phase dependence, hold 0, late input, saturation | 3, 4, S1b, S7, S8, S8b, S9, phase table |
| per-camera row cap; REST lower bound | 8, 12, W8 |
| event-only WebSocket route and limits; permit hand-off; `resync`; `epoch` | 9 |
| core-owned kind codes; sync index, async ports in cli | 1, 2, 6 |

**Round 3** (119c742; adversary BROKEN on the pending open and the age rule, plus the minors of the other two):

| finding | section |
|---|---|
| pending open starts with the expiry instant, so start and `max_open` depend on tick phase (A1) | 4 rule 7 (a pending entry keeps its original wall and mono; `max_open` counts from that mono), A1, phase table, appendix B |
| a later `Active` clears a recorded stop whatever the gap, so `hold = 0` merges (A2) | 4 rule 7 ("which activity"; merge only within `hold` of the stop; up to 4 pending entries per key, then coalesced and counted), A2, A2b |
| `Lost` on a pending open closes as `stopped` (A3) | 4 rule 6 and rule 7 (`source_lost`, truncated; `Lost` in a recorded stop is a no-op), A3, A3b |
| step output bound (A4) and the broadcast capacity | 4 "Step bound" (8 x keys + 8), 9 "Lag" (capacity 4,096; a burst beyond it is a `resync` by design), A4 |
| age rule deletes history after a temporary clock error | **dropped**: 8 (no age rule), 11 (key removed), open risks (risk removed), appendix C (probe removed); deviations list in "Decision" |
| writer ceiling fills in minutes; a dropped `Closed` plus a dropped `Opened` loses the event | 6 "How fast it fills", "What a drop costs"; risk 10 |
| retry forever only on transient errors | 6 writer task (transient vs permanent) |
| orphan sweep race | 6 (submit under the open-set mutex; the sweep reads open set, queue and in-flight id in one acquisition) |
| supported scale | "Decision" (`MAX_CAMERAS` = 1,024, 8,192 keys); 4 step bound; 6 sizes; 8 global bound |
| O(1) claim; deadline index | 4 "Cost and the deadline index", 6 |
| global row bound | 8 rule 3 (backstop 1,000,000 rows, largest camera first), risk 11, appendix C |
| cap evicts backward-step rows first | 8 rule 2 (one sentence) |
| 429 vs 503, principal key, 1008 (agreement with ADR 0008) | 9 limits table (principal = token id or user id; per-principal 429; global 503 with `Retry-After: 10`; data frame 1008) |
| sum of caps vs 256 permits; event socket bound | 9 "Joint invariant" (sum of every WebSocket and live class cap at most 128, validated at config load), 11 (bound 1 to 64) |
| health and storage message types | 9 "Messages" (`camera_health`, `storage_alert` reserved, defined by a later ticket, no other ADR depends on them) |
| drop the socket after the 5 s send timeout without a close frame | 9 limits table |
| Appendix C probe order | appendix C (the suspended probe no longer exists) |


**Round 4** (4ffeaa5; security PASS, reviewer BLOCK, adversary BROKEN; the round cap is 5):

| finding | section |
|---|---|
| token bucket depends on tick phase (full bucket anchored at `m`) | 3 (every popped deadline is evaluated at its own instant), 4 rule 7 (anchored token times; a take at a deterministic instant; a full bucket restarts at the take), R1, F fuzz, appendix B; M2 shows the round-3 engine failing the fuzz at seed 987 |
| bucket tokens lost across a long engine gap | 4 rule 7, G1, B1 (idle time earns no credit), appendix B |
| coinciding deadlines overwrite each other in the deadline index | 4 "Cost and the deadline index" (the type is part of the key), S3d |
| backstop DELETE about 1.9 s per 1,000 rows, cannot keep up, holds the lock (round-4 figures; restated from the time-ordered run in round 5) | 8 schema (`event_counts` table and triggers), 8 rule 3 (counts read once, water-filling in memory, per-camera indexed deletes of 250 rows, writer priority between statements), M5: 19,500 rows/s (24x the flood rate), median 1.8 ms, p99 11.8 ms, maximum 57 to 81 ms (checkpoint), W9 |
| backstop vs `events.max_rows_per_camera` interplay | 8 rule 3 ("Interplay of the two caps"), 11 |
| writer throughput with `synchronous=FULL` | 6 writer task (batches of 256 or 50 ms), M5 (round-4 figures 714 to 927/s unbatched vs about 14,000/s batched; restated from the time-ordered run in round 5), W10 |
| a retried `Closed` is silent | 6 "A stuck head is loud" (10 attempts or 30 s), W11 |
| start-up when `recover_open` or `next_id` fails | 5 "Start-up never guesses", W12 |
| the TLS owner ruling is missing; "optional rustls"; "server is http1 only" | "Owner rulings" (the ruling quoted, the UI-login bullet amended), 9 "Transport" (wss on the TLS listener, ws on loopback only, HTTP/1.1 upgrade by ALPN, no RFC 8441) |
| Origin rule | 9 "Auth" (cites cross-ADR R1; ADR 0009 owns the set and its keys) |
| 429 and 503 `Retry-After`; check order; invariant covers every permit class | 9 limits table (both `Retry-After: 5`), 9 "Auth" (auth, then Origin, then per principal, then global; a refusal never holds a permit), 9 "Joint invariant" (event WS, video WS, HTTP live, clips, downloads; sum at most 128) |
| WebSocket schemas | 9 "Messages" and 12 (`crates/wardenlens-api/events-ws.schema.json` with a Rust-types test; under `crates/` for R5) |
| `max_open` minimum 30 s is below the longest pending wait | 4 policy table, 11 (minimum 60 s) |
| rule 7 text must exclude lost stops | 4 rule 7 "Which activity" |
| stale numbers | 6 diagram (broadcast 4,096), 4 `step()` comment, 4 ordering phrase, downstream row label, soft limit raised to 8,192 (6, W4) |
| "one camera cannot evict another's" | Consequences (except under the global backstop, where the largest camera pays first) |

**Round 5** (this revision, the last; security PASS, reviewer BLOCK, adversary BROKEN, one major each):

| finding | section |
|---|---|
| the 50 ms prune lock-hold target is contradicted by the measured 57 ms maximum, and the cause (the checkpoint) is unmeasured | 8 rule 3 "Lock-hold target, restated", 10, M5, risk 6. Re-measured with the checkpoint off and on, time-ordered rows, the passive checkpoint timed separately: the `DELETE` itself holds the lock at most 7.2 ms; the whole-statement maximum (43 to 126 ms) is the `COMMIT`'s fsync tail, **not** the checkpoint (the checkpoint-off runs were not faster at the maximum). Target restated as the statement's own work at most 50 ms, excluding the checkpoint and the fsync tail (**superseded by amendment #390**: the target is now stated on the whole statement, p99 at most 50 ms, because the commit's tail is the statement's own work) |
| the checkpoint policy | risk 6 (owned by ADR 0005 and the index ticket; proposal: `PASSIVE` checkpoints from the storage loop, off the hot path) |
| every throughput figure restated from the time-ordered run | 6 writer (batches of 256: 15,000 to 26,500/s; one per apply 567 to 1,546/s), 8 counts and rule 3 (9,700 to 15,600 rows/s), M5 table |
| batch lock hold stated beside the prune figure | 6 writer and "Ports and the index" (median 9 ms; p99 12 to 17 ms off, about 33 ms default), 10, risk 6 |
| 30 s re-validation shares the index lock, so a stalled store ends the feed with 4401 | 9 re-validation bullet (own task, never in the send loop, 5 s timeout; 4401 only on a definite revoke, expiry or session end; error or timeout keeps the socket and retries; 1011 after 3 failed periods), limits table, W1, W2, W2b, risk 12 (in-memory principal and revocation cache owned by ADR 0009), 10 |
| `subscribe` copies the open set | 2 (`Arc<[Event]>` swapped once per step, O(1)) (**superseded by amendment #390**: the per-step rebuild was O(open), 540 microseconds; now a dirty flag and a lazy rebuild in `subscribe`) |
| per-principal cap of 4 | 9 limits table and 11 (`api.event_ws_per_principal`, default 4, range 1 to 16; UI shares one socket across tabs) |
| sweep wording; sweep timing | 6 orphan sweep (in-flight ids, plural; between batches; 250 rows per statement) |
| `event_counts` drift and CHECK | 8 (saturating delete trigger; per-camera compare and repair at start-up), risk 7 |
| end time near 2099 | 3 clamping (saturates at the largest `UnixMs`), S15, appendix B |
| the service `select!` | 6 (`biased`, intake first) |
| `recover_open` and the sweep statement size | 5 and 6 (250 rows per statement, one lock per statement) |
| delete loops | 8 rules 2 and 3 (stop when a statement deletes fewer rows than its `LIMIT`; the `LIMIT 250` form for the cap; one pass per run) |
| start-up wait is silent | 5 ("Start-up never guesses": health error after 10 attempts or 30 s), W12 |
| W9 to W12 have no owner | 4 scenario table (owner in each row), downstream rows |
| editorial: garbled deadline-index text, literal `\n` in M2, stale M3 "not measured", "never dropped" wording | 4 cost paragraph, M2, M3, Consequences |

**Amendment #390** (after the round-5 cap and the owner override; reviewer BLOCK and adversary BROKEN on round 5, security PASS; the
decision is unchanged, only the items below):

| item | section |
|---|---|
| 1. the open-set snapshot can miss or repeat a transition (the lock is per transition, the swap per step) | 2 and 6: the open-set mutex is held for the **whole step** (every `seq`, update, broadcast and `submit`), no await; section 9 "Connect sequence"; scenario W13 and appendix B (the service model: a subscriber before every transition, all tick schedules, the fuzz; the round-5 design and a dirty-flag mutant fail it) |
| 2. the per-step `Arc<[Event]>` rebuild is O(open): 517 to 540 microseconds at 8,192 open events, 85 percent of a core, breaks the R7 CI case | 2 (dirty flag, lazy rebuild in `subscribe`, `Arc<[Arc<Event>]>`; per-input cost restated: 0.13 microseconds), 6, 10 (a full 1,024-item queue costs about 0.13 ms), M6 and appendix E (the benchmark and its command), downstream row |
| 3. the prune lock-hold target is stated dishonestly | 8 rule 3 "Lock-hold target (restated)" (whole statement, p99 at most 50 ms, measured 10.5 to 16.3 ms; maximum 43 to 126 ms an unbounded tail that grows with the pages dirtied, about 2 per row; checkpoint-off runs worse, not equal; `LIMIT` may be lowered by the index ticket), 8 retention, 10, risk 6, M5 "What it shows", M7 and appendix F (509 against 6 WAL pages), the round-5 history rows marked superseded |
| minor: the 1011 close lands at about 95 s, not 90 s | 9 re-validation bullet, limits table, W1 (**the "never before 90 s" bound was wrong; corrected in round 2 below**) |
| minor: at most one outstanding re-validation per socket (skip and count a period); upgrade lookup timeout answers 503; W1 asserts the blocking-thread count | 9 re-validation bullet, W1 |
| minor: a shared sweeper must check concurrently, or one task per socket | 9 re-validation bullet |
| minor: clamp `api.event_ws_per_principal` to `api.event_ws_max_connections` and log | 9 limits table, 11 (**replaced in round 4 by a config-load refusal**) |
| minor: the API row lists the 1011 and single-in-flight tests | Downstream, API row |
| minor: the start-up count repair compares first, or runs before the recorders start | 8 (round 1 put it in the open and migrate step; **replaced in round 2 by an explicit call from `serve`**; the `SUM(n)` pre-check is rejected: it misses compensating drift), downstream index row |
| minor: rule 3's "no per-run budget" contradicts "one pass per run" | 8 rule 3 ("no fixed total statement budget": the quotas of one pass bound the run) |
| minor: the sweep text about in-flight ids is redundant | 6 orphan sweep (one description kept) |
| minor: appendix D stops on the row count, not on the requested `k` | appendix D (`got = rowcount`, stop when `got < k`); the recorded runs deleted exactly the planned rows, so they stand |
| minors: the r3, r4 and r5 security minors in the PR #336 history | r3 and r4 were folded in round 5 (rows above); r5: single outstanding re-validation (9, W1) and the accepted revocation window (risk 12) |
| owner follow-up: `GET /api/v1/events/ws` is documented in `docs/openapi.json`, frames only by the schema file (ADR 0010 section 7 check 1) | 12 |
| owner action: axum `ws` approved 2026-11-29 | Owner actions |
| ADR 0009 section 7 and risk 7 (PR #392): re-validation reads the in-memory snapshot; revocation up to 300 s while the refresher is stalled (**for an open socket about 390 s, corrected in round 2 below**); a store stall no longer fails re-validation until the snapshot is more than 300 s stale | 9 "Where re-validation reads", W1 and W2b (forms A and B; 1011 rule applies to cache or store unavailability as ADR 0009 defines it; the 1011 lands at about 95 s), risk 12 |
| every events-engine task carries `Blocked by: #390` | Downstream tickets (preamble) |
| ADR 0009 amendment #404 (round 3): its "Timeouts" has two figures, 2 s for lookups and upgrades and 2.5 s for write steps; the form-B auth-path writes (logout delete and the like) take these 16 lookup permits, so the bound stays 16 + 128 for form A and 16 + 8 login jobs + 2 for form B | 9 lookup bullet |
| ADR 0009 amendment #404 (round 4): W1's outstanding-lookup counter also counts the auth-write closures and (since #410) every request-path route closure (all under the 16 permits); ADR 0004's `last_used_at` is written by ADR 0009's flusher | 9 lookup bullet, W1 |

**Amendment #390, round 2** (PR #397 round 1: security BLOCK, reviewer BLOCK, adversary BROKEN; the prototype and M6 and M7 reproduced):

| finding | section |
|---|---|
| major: in form B an open socket's revocation window is about 390 s, not 300 s (ADR 0009 section 7 rule 4 and risk 7): 300 s for new requests, then three failed periods, and the socket closes with 1011, not 4401 | 9 "Where re-validation reads" (b), W2b, W1 form B (1011 within 90 s of the snapshot going too stale), risk 12 (accepted risk), the round-1 history row |
| major: the 1011 "never before 90 s" lower bound is false; the real window is 60 to 95 s from the stall | 9 re-validation bullet ("When the 1011 lands": `L + 90` to `L + 95 s` after the socket's last successful check `L`, about 60 to 95 s from the stall, about 90 s under a stall right after a check), limits table, W1 (asserted per socket relative to `L`, the stall starting right after a check), risk 12 |
| major: the count repair inside `Index::open` would also run in CLI processes | 8 (an explicit start-up call from `serve`, before the recorders, storage, writer and auth refresher spawn, in one `BEGIN IMMEDIATE` transaction; CLI opens never run it), downstream index row (with a test) |
| major: form-A upgrade lookups that time out leak blocking threads without bound | 9 upgrade-lookup bullet (a semaphore of 16, the permit released inside the blocking closure; **the `try_acquire` and "503 at once" were replaced by `acquire` inside the 2 s deadline in round 4**), W1 (**the bound "16 plus one per open socket" was false, corrected in round 3 below**), risk 12 |
| minor: assert each snapshot equals the log folded to its own `seq` | appendix B (`register`, `fold_to`), M2 |
| minor: the fuzz checks each subscriber after every later step, not only at the end | appendix B (`svc_run`: incremental per-step check against the engine's open set), M2 |
| minor: the "dirty not set on `Updated`" mutant as a fourth W13 mode | appendix B (`Mode::NewNoDirtyOnUpdate`; W13 gains an `Updated`), M2, W13 row |
| minor: re-run the prototype and record the results | M2 (the W13 output block and the fuzz line, re-run on the final appendix B: 125 scenario runs, 33,000 fuzz runs, 1,224,038 subscribers, 0 violations for `New`; every mutant fails) |
| minor: resync worst case at 64 sockets (about 7.7 ms), bounded by the caps | 2 "Worst cases" |
| minor: a large realistic step (8,192 closes exceed the 4,096 broadcast capacity, a resync storm) and the pathological step, with estimates (about 3 to 10 ms and 10 to 40 ms) | 2 "Worst cases" |
| minor: `subscribe` blocks a tokio worker: state it, measure it, or use `block_in_place` | 2 "Worst cases" (stated; the implementing ticket measures the p99 under a 64-socket resync and wraps in `block_in_place` above 1 ms) |
| follow-up (the controller files it): the ADR 0008 Owner actions still carry the axum `ws` approval as open | not this ADR |

**Amendment #390, round 3** (PR #397 round 2: security PASS, reviewer BLOCK, adversary BROKEN, one shared major; every number in the prototype and M6 and M7 reproduced):

| finding | section |
|---|---|
| major: "16 plus one per open socket" is false, because an abandoned re-validation lookup outlives the 1011 close; the bound is 16 plus the sockets open at any time since the stall began, at most 16 + `api.event_ws_max_connections`; W1 asserts at most 32 over the whole 120 s and that the count falls to 0 on release; a socket is never held open until its lookup returns | 9 "The credential lookup on the request path" (the bound and the prohibition), W1, risk 12, the round-2 history row |
| minor: define `L` as the tick start of the last successful check, with fixed-rate ticks (`interval`, `MissedTickBehavior::Skip`, not sleep-after) | 9 re-validation bullet "When the 1011 lands" |
| minor: W1 form B must stall the refresher explicitly to reach its 1011 case | W1 (form B) |
| minor: pathological step arithmetic (65,544 x 0.43 to 1.13 µs = about 28 to 74 ms) and a measurement row | 2 "Worst cases", downstream events service row |
| minor: the section 9 "Lag" text (a `Shutdown` with the events actually open fits) contradicts section 2 "Worst cases" (8,192 closes exceed 4,096) | 9 "Lag" (a handful of open events fits; thousands open is a `resync` for everyone, by design) |
| minor: one semaphore for every form-A credential lookup on the request path (REST, the event socket upgrade, and by reference the ADR 0008 video socket); the terms "lookup permit" and "connection permit"; the REST lookups are bounded too (security r2 note) | 9 "The credential lookup on the request path", risk 12, downstream API row. ADR 0008's own form-A text should cite it (a follow-up; ADR 0008 is not edited here) |
| minor: count repair on `SQLITE_BUSY` logs a warning and continues, with a test; it runs before the HTTP listener and the #59 start-up reconciliation too | 8 count repair, downstream index row |
| minor: fuzz time stated as "under a minute" | appendix intro |

**Amendment #390, round 4** (PR #397 round 3: security PASS, reviewer BLOCK, adversary BROKEN, one major each; every number reproduced):

| finding | section |
|---|---|
| major (reviewer): "at most 80" was presented as process-wide but ignores ADR 0008's re-validations, which follow section 9 exactly; the 80 is scoped to the event socket and the process-wide bound is 16 + the long-lived responses of every ADR 0008 section 7 class open since the stall began, at most 16 + 128 = 144; W1 stays at most 32 | 9 "The bound on outstanding blocking lookups", risk 12 |
| major (adversary, from the round-2 ruling): a 16-permit `try_acquire` refuses healthy REST traffic during a normal 9 to 126 ms lock hold; the permit is taken with `acquire` inside the existing 2 s deadline and the request answers `503` only when the deadline passes, for REST and upgrades alike; the permit is still released inside the blocking closure, so the thread bound stays 16 | 9 "The credential lookup on the request path", W1 (a healthy 126 ms wait still succeeds), risk 12, downstream API row, the round-2 row |
| minor: the premise "no new socket opens during a form-A stall, because its own upgrade lookup stalls" in one clause | 9 (the bound) |
| minor: W1 asserts an instrumented outstanding-lookup count, not the runtime thread count | 9, W1 |
| major (#490 review): re-validation lookups take the authenticated share of the 16 lookup permits, not no permit; the bound on outstanding lookups is 16 and the second term ("plus the sockets") and its rationale are dropped; an unauthenticated flood cannot fail a period | 9 (the bound), W1, risk 12, the downstream API row, ADR 0009 section 7 rule 3 |
| major (#490 adversary): ticks count from `L`, the start of the upgrade's own lookup, not from the end of the upgrade (a 1.9 s lookup pushed the 1011 to `L + 96.9 s`) | 9 "When the 1011 lands" |
| minor: `L` for a socket with no successful re-validation: `interval_at(open + 30 s)` with `L` = the upgrade lookup's start; no doubled first lookup (**now `L + 30 s`: the row above**) | 9 "When the 1011 lands" |
| minor: terminology: "holds no socket-cap permit" where that is meant | 9 |
| minor: clamp vs refuse: refuse `api.event_ws_per_principal` above `api.event_ws_max_connections` at config load, as ADR 0008 section 7 does; the default is `min(4, max)` so small caps give no warning | 9 limits table, 11, downstream API row, the round-1 row |
| minor: W1 form B "unless ADR 0009's shared-lock fallback is in use" | W1 |
| minor: merge main (ADR 0009) before gating | done (the branch merges `origin/main`) |
| security minors, not this ADR: ADR 0009 form-B auth-path writes leave abandoned threads unbounded (#404); the process-wide ADR 0008 figure (#396) | cited here, owned there |

**Amendment #408** (the minors of round 4 and of #414, checked against the code of today):

| finding | section |
|---|---|
| minor: the 1011 window of a socket that was never re-validated | no change: settled by #490 (ticks count from `L`, the start of the upgrade's own lookup), 9 "When the 1011 lands" |
| minor: `timeout(2 s, acquire_owned())` followed by the lookup reads as two budgets of 2 s | 9 "The credential lookup on the request path" (one `timeout_at`), downstream API row |
| minor: what bounds the requests that wait for a lookup permit | 9 "The credential lookup on the request path" (the 64 in-flight slots; the effect on requests without a credential) |
| minor: the port takes `EventLimit`, not `usize`; the meaning of `from == to` (#414) | 2 the port sketch, 8 "List query", 12 |

## Appendix: prototype and probe sources (synthetic data only; re-runnable)

Re-run in a scratch directory made with `mktemp -d`, then delete it. **A** needs the existing cargo registry cache
(`cargo run --offline --release`); **B** is `rustc --edition 2021 -O engine.rs && ./engine` (the fuzz, under a minute, is `./engine fuzz`); **E** is `rustc --edition 2021 -O snap.rs && ./snap`; **F** is `python3 -I walpages.py <dir>` with `<dir>` any scratch directory (tmpfs is fine: it counts pages, not time); **C** is `python3 -I schema.py`; **D** is `python3 -I bench.py <dir> [rows per delete statement] [wal_autocheckpoint pages, 0 = off]` with `<dir>` on a real disk (not tmpfs), about 100 MB of data and up to 330 MB of WAL with the checkpoint off.
The `P` phase-table check lives inside B, the fuzz is `./engine fuzz`. To mutation-check, change one guard at a time (the list in M2) and see an assertion fail.

### A. M1: broadcast latency and lag

`Cargo.toml`:

```toml
[package]
name = "adr7m1"
version = "0.0.0"
edition = "2021"
[dependencies]
tokio = { version = "=1.54.1", default-features = false, features = ["rt", "sync", "time", "macros"] }
```

`src/main.rs`:

```rust
use std::time::Instant;
use tokio::sync::broadcast;
#[tokio::main(flavor = "current_thread")]
async fn main() {
    // (a) latency: 10_000 sends, one receiver task, send -> recv wake.
    let (tx, mut rx) = broadcast::channel::<(u64, Instant)>(256);
    let h = tokio::spawn(async move {
        let mut lat = Vec::new();
        while let Ok((_, t)) = rx.recv().await { lat.push(t.elapsed().as_nanos() as u64); }
        lat
    });
    for i in 0..10_000u64 { tx.send((i, Instant::now())).ok(); tokio::task::yield_now().await; }
    drop(tx);
    let mut lat = h.await.unwrap(); lat.sort();
    println!("latency n={} p50={}ns p99={}ns max={}ns", lat.len(), lat[lat.len() / 2], lat[lat.len() * 99 / 100], lat[lat.len() - 1]);
    // (b) lag: capacity 4, 10 sends before any recv.
    let (tx, mut rx) = broadcast::channel::<u64>(4);
    for i in 0..10u64 { tx.send(i).unwrap(); }
    println!("first recv: {:?}", rx.recv().await);
    println!("second recv: {:?}", rx.recv().await);
    println!("third recv: {:?}", rx.recv().await);
    // (c) send with no receivers
    let (tx, rx) = broadcast::channel::<u64>(4); drop(rx);
    println!("send with no receivers: {:?}", tx.send(1));
}
```

### B. M2: engine prototype (`engine.rs`)

```rust
// Throwaway prototype of the ADR 0007 engine rules (round 5) and of the service's open-set publication (amendment #390). std only, synthetic data. Not production code.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
const T0: i64 = 1_700_000_000_000; // a valid UnixMs
const MAXCAP: i64 = 3_600_000;
const MAX_WALL: i64 = 4_102_444_799_999; // the largest UnixMs (end of 2099)
const BURST: u64 = 10;
const MAX_PEND: usize = 4; // pending opens per key
const REFILL_MS: u64 = 10_000;
#[derive(Clone, Copy, PartialEq, Debug)] enum St { Active, Inactive }
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)] enum Reason { Stopped = 1, MaxDuration = 2, SourceLost = 3, Restart = 4 }
#[derive(Clone, Copy, PartialEq, Debug)] enum Inp { Sig(char, u8, u8, St), Lost(char, u8), Tick, Shutdown }
// Normalised record: no ids, so runs with different tick phases compare equal.
#[derive(Clone, PartialEq, Debug, PartialOrd)]
struct Rec { cam: char, kind: u8, change: &'static str, srcs: u8, start: i64, end: Option<i64>, reason: Option<Reason> }
struct Open { seen: u8, sw: i64, sm: u64, hold: Option<(u64, i64)> }
// A deferred open keeps its ORIGINAL arrival (wall and mono); `stop` is the recorded stop (wall, mono); `lost` = the stop was a Lost.
struct Pend { sw: i64, sm: u64, srcs: u8, stop: Option<(i64, u64)>, lost: bool }
struct Key { active: u8, latched: u8, ev: Option<Open>, pend: Vec<Pend>, tokens: u64, refill_at: u64, burst: u64 }
struct Eng { keys: BTreeMap<(char, u8), Key>, hold: u64, max: u64, last: u64, burst: u64, coalesced: u64 }
impl Key {
    fn new(burst: u64) -> Self { Key { active: 0, latched: 0, ev: None, pend: Vec::new(), tokens: burst, refill_at: 0, burst } }
    // Token times are anchored: token k arrives at `anchor + k * REFILL_MS`. A take happens at a deterministic instant (the
    // input's mono for a direct open, the token's own deadline for a deferred one), so the bucket never depends on when
    // expiry ran. A full bucket restarts its clock at the take (`anchor = t`): no credit for idle time beyond the burst.
    fn refill(&mut self, t: u64) {
        let n = t.saturating_sub(self.refill_at) / REFILL_MS;
        if self.tokens + n >= self.burst { self.tokens = self.burst; self.refill_at = t; }
        else { self.tokens += n; self.refill_at = self.refill_at.saturating_add(n * REFILL_MS); }
    }
    fn take(&mut self, t: u64) -> bool { self.refill(t); if self.tokens > 0 { self.tokens -= 1; true } else { false } }
    // The instant the next pending open can take a token (tokens are 0 whenever a pending entry exists).
    fn token_at(&self) -> u64 { if self.tokens > 0 { self.refill_at } else { self.refill_at.saturating_add(REFILL_MS) } }
}
// ended >= started, duration <= 1 h, and never past the largest UnixMs (ERR-1: saturate, do not overflow or fail UnixMs::new)
fn clamp(end: i64, start: i64) -> i64 { end.max(start).min(start.saturating_add(MAXCAP)).min(MAX_WALL) }
impl Eng {
    fn new(hold: u64, max: u64) -> Self { Self::with_burst(hold, max, BURST) }
    fn with_burst(hold: u64, max: u64, burst: u64) -> Self { Eng { keys: BTreeMap::new(), hold, max, last: 0, burst, coalesced: 0 } }
    fn open(k: &mut Key, id: (char, u8), srcs: u8, sw: i64, sm: u64, out: &mut Vec<Rec>) {
        k.ev = Some(Open { seen: srcs, sw, sm, hold: None });
        out.push(Rec { cam: id.0, kind: id.1, change: "opened", srcs, start: sw, end: None, reason: None });
    }
    fn close(k: &mut Key, id: (char, u8), end: i64, r: Reason, out: &mut Vec<Rec>) {
        if let Some(e) = k.ev.take() {
            out.push(Rec { cam: id.0, kind: id.1, change: "closed", srcs: e.seen, start: e.sw, end: Some(clamp(end, e.sw)), reason: Some(r) });
        }
    }
    // Every deadline (hold, max_open, token) of a key is evaluated at its OWN instant, in deadline order, up to `m`;
    // the deadline TYPE is part of the order (Hold < Max < Token), so deadlines that coincide on one key all fire.
    fn expire(&mut self, m: u64, out: &mut Vec<Rec>) {
        let (max, hold) = (self.max, self.hold);
        for (id, k) in self.keys.iter_mut() {
            loop {
                let mut due: Option<(u64, u8)> = None;
                if let Some(e) = &k.ev {
                    if let Some((dl, _)) = e.hold { due = Some((dl, 0)); }
                    let mx = (e.sm.saturating_add(max), 1u8);
                    due = Some(due.map_or(mx, |d| d.min(mx)));
                } else if !k.pend.is_empty() { due = Some((k.token_at(), 2)); }
                let Some((d, ty)) = due else { break };
                if d > m { break; }
                match ty {
                    0 | 1 if k.ev.as_ref().map_or(false, |e| e.hold.is_some()) => {
                        let stop = k.ev.as_ref().unwrap().hold.unwrap().1; Self::close(k, *id, stop, Reason::Stopped, out); // no latch
                    }
                    1 => {
                        let e = k.ev.as_ref().unwrap(); let end = e.sw + max as i64;
                        k.latched |= k.active; k.active = 0; // per-source latch, only for sources still active
                        Self::close(k, *id, end, Reason::MaxDuration, out);
                    }
                    _ => {
                        k.take(d); // at the token's own instant
                        let p = k.pend.remove(0);
                        Self::open(k, *id, p.srcs, p.sw, p.sm, out); // started at the ORIGINAL arrival; max_open counts from it
                        match (p.stop, p.lost) {
                            (Some((sw, _)), true) => Self::close(k, *id, sw, Reason::SourceLost, out),
                            (Some((sw, sm)), false) => { if let Some(e) = &mut k.ev { e.hold = Some((sm.saturating_add(hold), sw)); } }
                            (None, _) => {}
                        }
                    }
                }
            }
        }
    }
    fn step(&mut self, inp: Inp, wall: i64, mono: u64, out: &mut Vec<Rec>) {
        let m = mono.max(self.last); // an earlier mono counts as arriving at the last one
        self.last = m;
        self.expire(m, out);
        let (hold, burst) = (self.hold, self.burst);
        match inp {
            Inp::Sig(c, kind, src, st) => {
                let bit = 1u8 << src;
                let id = (c, kind);
                let k = self.keys.entry(id).or_insert_with(|| Key::new(burst));
                match st {
                    St::Active => {
                        if k.latched & bit != 0 { return; }
                        k.active |= bit;
                        if let Some(e) = &mut k.ev {
                            e.hold = None;
                            if e.seen & bit == 0 { e.seen |= bit; out.push(Rec { cam: c, kind, change: "updated", srcs: e.seen, start: e.sw, end: None, reason: None }); }
                        } else if !k.pend.is_empty() {
                            let full = k.pend.len() >= MAX_PEND;
                            let last = k.pend.last_mut().unwrap();
                            let flap = matches!(last.stop, Some((_, sm)) if !last.lost && m.saturating_sub(sm) < hold);
                            if last.stop.is_none() { last.srcs |= bit; } // same activity
                            else if flap { last.srcs |= bit; last.stop = None; } // within the hold of the stop
                            else if !full { k.pend.push(Pend { sw: wall, sm: m, srcs: bit, stop: None, lost: false }); } // a new activity gets its own entry
                            else { last.srcs |= bit; last.stop = None; last.lost = false; self.coalesced += 1; } // no free entry: coalesced, counted
                        }
                        else if k.take(m) { Self::open(k, id, bit, wall, m, out); }
                        else { k.pend.push(Pend { sw: wall, sm: m, srcs: bit, stop: None, lost: false }); }
                    }
                    St::Inactive => {
                        if k.latched & bit != 0 { k.latched &= !bit; return; }
                        k.active &= !bit;
                        if k.active == 0 {
                            if let Some(e) = &mut k.ev { if e.hold.is_none() { e.hold = Some((m.saturating_add(hold), wall)); } }
                            else if let Some(p) = k.pend.last_mut() { if p.stop.is_none() { p.stop = Some((wall, m)); } }
                        }
                    }
                }
            }
            Inp::Lost(c, src) => {
                let bit = 1u8 << src;
                for (id, k) in self.keys.iter_mut().filter(|(id, _)| id.0 == c) {
                    k.latched &= !bit;
                    let holding = k.ev.as_ref().map_or(false, |e| e.hold.is_some());
                    if holding { continue; } // a hold completes as `stopped`
                    k.active &= !bit;
                    if k.active == 0 {
                        if k.ev.is_some() { Self::close(k, *id, wall, Reason::SourceLost, out); }
                        else if let Some(p) = k.pend.last_mut() { if p.stop.is_none() { p.stop = Some((wall, m)); p.lost = true; } } // Lost on a pending open: source_lost; in a hold it is a no-op
                    }
                }
            }
            Inp::Tick => {}
            Inp::Shutdown => {
                for (id, k) in self.keys.iter_mut() { Self::close(k, *id, wall, Reason::Restart, out); k.pend.clear(); k.active = 0; }
            }
        }
        self.expire(m, out); // hold = 0 and deferred opens
    }
}
// A scenario: (mono, wall offset from T0 or None for = mono, input). `period` inserts Ticks.
type Ev = (u64, Option<i64>, Inp);
fn run(hold: u64, max: u64, burst: u64, evs: &[Ev], period: Option<u64>, end: u64) -> Vec<Rec> { run_off(hold, max, burst, evs, period, period, u64::MAX, end) }
// `first` is the time of the first periodic tick (the tick phase); periodic ticks stop after `stop`.
fn run_off(hold: u64, max: u64, burst: u64, evs: &[Ev], period: Option<u64>, first: Option<u64>, stop: u64, end: u64) -> Vec<Rec> {
    let mut e = Eng::with_burst(hold, max, burst); let mut out = Vec::new();
    drive(evs, period, first, stop, end, &mut |inp, w, m| e.step(inp, w, m, &mut out));
    out
}
// The input loop shared by every run: events and periodic ticks in time order, then a final tick at `end`.
fn drive(evs: &[Ev], period: Option<u64>, first: Option<u64>, stop: u64, end: u64, f: &mut dyn FnMut(Inp, i64, u64)) {
    let mut next = first;
    let mut i = 0;
    loop {
        let ev_t = evs.get(i).map(|x| x.0);
        match (ev_t, next) {
            (Some(t), Some(n)) if n < t => { f(Inp::Tick, T0 + n as i64, n); next = Some(n + period.unwrap()); }
            (Some(t), _) => { let (m, w, inp) = evs[i]; f(inp, T0 + w.unwrap_or(m as i64), m); let _ = t; i += 1; }
            (None, Some(n)) if n <= end.min(stop) => { f(Inp::Tick, T0 + n as i64, n); next = Some(n + period.unwrap()); }
            _ => break,
        }
    }
    f(Inp::Tick, T0 + end as i64, end);
}
fn norm(mut v: Vec<Rec>) -> Vec<Rec> { v.sort_by(|a, b| a.partial_cmp(b).unwrap()); v }
fn closed(v: &[Rec]) -> Vec<(i64, Reason)> { v.iter().filter(|r| r.change == "closed").map(|r| (r.end.unwrap() - T0, r.reason.unwrap())).collect() }
fn opened(v: &[Rec]) -> usize { v.iter().filter(|r| r.change == "opened").count() }
use Inp::*; use St::*;

// ---- the service layer (amendment #390): what the engine task does with each step's transitions ----
// `Mode::New` holds the open-set mutex for the WHOLE step and rebuilds the snapshot lazily (a dirty flag, rebuilt in `subscribe`).
// `Mode::Old` is the round-5 design: the lock is taken per transition and the snapshot is swapped once per step (kept as a mutant:
// it must fail W13). `Mode::NewNoDirty` and `Mode::NewNoDirtyOnUpdate` are mutants of the new design: the dirty flag is never set after the first rebuild, or is not set by an `Updated`.
#[derive(Clone, Copy, PartialEq, Debug)] enum Mode { Old, New, NewNoDirty, NewNoDirtyOnUpdate }
struct Shared { seq: u64, next_id: u64, open: BTreeMap<u64, Rec>, by_key: BTreeMap<(char, u8), u64>, log: Vec<(u64, &'static str, u64, Rec)>, snap: BTreeMap<u64, Rec>, dirty: bool }
fn apply(g: &mut Shared, r: &Rec, mode: Mode) {
    g.seq += 1; let key = (r.cam, r.kind);
    let id = if r.change == "opened" { g.next_id += 1; g.by_key.insert(key, g.next_id); g.next_id } else { *g.by_key.get(&key).expect("update or close without an open event") };
    if r.change == "closed" { g.open.remove(&id); g.by_key.remove(&key); } else { g.open.insert(id, r.clone()); }
    g.log.push((g.seq, r.change, id, r.clone()));
    if mode != Mode::NewNoDirty && !(mode == Mode::NewNoDirtyOnUpdate && r.change == "updated") { g.dirty = true; }
}
fn subscribe(g: &mut Shared, mode: Mode) -> (u64, BTreeMap<u64, Rec>) {
    if mode != Mode::Old && g.dirty { g.snap = g.open.clone(); g.dirty = false; } // lazy rebuild, only when something changed
    (g.seq, g.snap.clone())
}
type Sig = (char, u8, u8, i64);
fn sig(r: &Rec) -> Sig { (r.cam, r.kind, r.srcs, r.start) }
fn fold_to(log: &[(u64, &'static str, u64, Rec)], seq: u64) -> BTreeMap<u64, Rec> {
    let mut c = BTreeMap::new();
    for (_, ch, id, r) in log.iter().filter(|x| x.0 <= seq) { if *ch == "closed" { c.remove(id); } else { c.insert(*id, r.clone()); } }
    c
}
struct Client { n: usize, seq: u64, state: BTreeMap<u64, Rec> }
fn sigs(m: &BTreeMap<u64, Rec>) -> Vec<Sig> { m.values().map(sig).collect() }
// A new subscriber: its snapshot must equal the log folded up to its own `seq` (this alone catches a stale or a repeated snapshot).
fn register(g: &mut Shared, mode: Mode, clients: &mut Vec<Client>, bad: &mut Vec<String>) {
    let (seq, snap) = subscribe(g, mode); let n = clients.len();
    if sigs(&snap) != sigs(&fold_to(&g.log, seq)) && bad.len() < 50 { bad.push(format!("subscriber {n}: snapshot at seq {seq} {:?} != the log folded to its seq {:?}", sigs(&snap), sigs(&fold_to(&g.log, seq)))); }
    clients.push(Client { n, seq, state: snap });
}
// Runs the engine and the service; a subscriber tries to take the lock before every transition of every step and after the last.
// With the whole-step lock `try_lock` fails mid-step, so that subscriber is served the moment the step ends (it blocked on the
// mutex); with a per-transition lock it is served mid-step. Checks: (1) each snapshot equals the log folded to its own seq;
// (2) after EVERY later step that changed anything, each subscriber (its snapshot plus the events with a larger `seq`, applied
// incrementally) equals the engine's open set at that moment, not only at the end. Returns (served mid-step, subscribers, violations).
fn svc_run(hold: u64, max: u64, burst: u64, evs: &[Ev], period: Option<u64>, first: Option<u64>, stop: u64, end: u64, mode: Mode) -> (usize, usize, Vec<String>) {
    let mut e = Eng::with_burst(hold, max, burst);
    let sh = Mutex::new(Shared { seq: 0, next_id: 0, open: BTreeMap::new(), by_key: BTreeMap::new(), log: Vec::new(), snap: BTreeMap::new(), dirty: true });
    let mut clients: Vec<Client> = Vec::new(); let mut mid = 0usize; let mut bad: Vec<String> = Vec::new();
    let eng_set = |e: &Eng| -> BTreeSet<Sig> { e.keys.iter().filter_map(|(id, k)| k.ev.as_ref().map(|o| (id.0, id.1, o.seen, o.sw))).collect() };
    drive(evs, period, first, stop, end, &mut |inp, w, m| {
        let mut out = Vec::new(); e.step(inp, w, m, &mut out);
        if out.is_empty() { return; } // nothing changed: no snapshot, no subscriber and no engine state can differ
        let mut whole = if mode != Mode::Old { Some(sh.lock().unwrap()) } else { None }; // the whole step under one acquisition
        let mut blocked = 0usize;
        for i in 0..=out.len() {
            match sh.try_lock() { Ok(mut g) => { register(&mut g, mode, &mut clients, &mut bad); mid += 1; } Err(_) => blocked += 1 }
            if i < out.len() { match whole.as_mut() { Some(g) => apply(g, &out[i], mode), None => apply(&mut sh.lock().unwrap(), &out[i], mode) } }
        }
        if mode == Mode::Old { let mut g = sh.lock().unwrap(); g.snap = g.open.clone(); } // round 5: one swap per step
        drop(whole);
        for _ in 0..blocked { let mut g = sh.lock().unwrap(); register(&mut g, mode, &mut clients, &mut bad); } // woken when the step ended
        let g = sh.lock().unwrap(); let eng = eng_set(&e);
        for c in clients.iter_mut() {
            for (_, ch, id, r) in g.log.iter().filter(|x| x.0 > c.seq) { if *ch == "closed" { c.state.remove(id); } else { c.state.insert(*id, r.clone()); } }
            c.seq = g.seq;
            let ss = sigs(&c.state); let set: BTreeSet<Sig> = ss.iter().cloned().collect(); let keys: BTreeSet<(char, u8)> = ss.iter().map(|s| (s.0, s.1)).collect();
            if (ss.len() != set.len() || keys.len() != ss.len() || set != eng) && bad.len() < 50 { bad.push(format!("subscriber {} after the step at mono {m} holds {set:?}, engine has {eng:?}", c.n)); }
        }
    });
    let g = sh.lock().unwrap(); let svc: BTreeSet<Sig> = g.open.values().map(sig).collect(); let eng = eng_set(&e);
    if svc != eng { bad.push(format!("service open set {svc:?} != engine {eng:?}")); }
    (mid, clients.len(), bad)
}

// ---- random-sequence phase check and invariants (round 5) ----
fn rnd(s: &mut u64) -> u64 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s }
fn gen(seed: u64) -> (u64, u64, u64, Vec<Ev>, u64) {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    for _ in 0..4 { rnd(&mut s); }
    let burst = if rnd(&mut s) % 10 < 7 { 1 + rnd(&mut s) % 3 } else { 1 + rnd(&mut s) % 10 };
    let hold = [0u64, 1000, 5000][(rnd(&mut s) % 3) as usize];
    let max = [30_000u64, 60_000, 600_000][(rnd(&mut s) % 3) as usize];
    let (mut evs, mut t) = (Vec::new(), 0u64);
    for _ in 0..(20 + rnd(&mut s) % 40) {
        t += match rnd(&mut s) % 20 { 0..=1 => rnd(&mut s) % 150_000, 2..=9 => rnd(&mut s) % 30_000, _ => rnd(&mut s) % 3000 };
        let cam = if rnd(&mut s) % 10 == 0 { 'b' } else { 'a' };
        let (kind, src) = (if rnd(&mut s) % 8 == 0 { 2 } else { 1 }, (rnd(&mut s) % 2) as u8);
        let inp = match rnd(&mut s) % 8 { 0..=3 => Sig(cam, kind, src, Active), 4..=6 => Sig(cam, kind, src, Inactive), _ => Lost(cam, src) };
        evs.push((t, None, inp));
    }
    (burst, hold, max, evs, t)
}
// Invariants on the un-normalised output of one run: per key at most one open event, no overlap, ended >= started,
// duration <= max_open, sources never shrink, every Opened is Closed.
fn check(out: &[Rec], max: u64, ctx: &str) {
    let mut st: BTreeMap<(char, u8), Option<(i64, u8)>> = BTreeMap::new(); let mut last_end: BTreeMap<(char, u8), i64> = BTreeMap::new();
    for r in out {
        let k = (r.cam, r.kind); let cur = st.entry(k).or_insert(None);
        match r.change {
            "opened" => { assert!(cur.is_none(), "{ctx}: two open events on {k:?}"); assert!(r.start >= *last_end.get(&k).unwrap_or(&i64::MIN), "{ctx}: overlap on {k:?}"); *cur = Some((r.start, r.srcs)); }
            "updated" => { let c = cur.as_mut().unwrap_or_else(|| panic!("{ctx}: update without open")); assert!(r.srcs & c.1 == c.1, "{ctx}: sources shrank"); c.1 = r.srcs; }
            _ => { let c = cur.take().unwrap_or_else(|| panic!("{ctx}: close without open")); let end = r.end.unwrap();
                   assert!(end >= c.0, "{ctx}: ended before started"); assert!(end - c.0 <= max as i64, "{ctx}: duration {} > max_open {}", end - c.0, max); last_end.insert(k, end); }
        }
    }
    assert!(st.values().all(|v| v.is_none()), "{ctx}: an Opened was never Closed");
}
fn fuzz(n: u64) {
    let mut runs = 0u64; let mut svc_subs = 0usize; let mut svc_runs = 0u64;
    for seed in 1..=n {
        let (burst, hold, max, evs, t) = gen(seed);
        let end = t + 2_000_000; let stop = t + 60_000;
        let base = run_off(hold, max, burst, &evs, None, None, 0, end);
        check(&base, max, &format!("seed {seed} (burst {burst}, hold {hold}, max {max})"));
        let bn = norm(base);
        for p in [7u64, 250, 997, 3001, 150_000] { for first in [p, p / 3 + 1] {
            let got = norm(run_off(hold, max, burst, &evs, Some(p), Some(first), stop, end)); runs += 1;
            assert_eq!(bn, got, "seed {seed} (burst {burst}, hold {hold}, max {max}) differs at tick period {p} first {first}");
            // amendment #390: every subscriber (one before each transition of each step) ends with the engine's open set
            let (_, n, bad) = svc_run(hold, max, burst, &evs, Some(p), Some(first), stop, end, Mode::New); svc_subs += n; svc_runs += 1;
            assert!(bad.is_empty(), "seed {seed} period {p} first {first}: {bad:?}");
        } }
        let (_, n, bad) = svc_run(hold, max, burst, &evs, None, None, 0, end, Mode::New); svc_subs += n; svc_runs += 1;
        assert!(bad.is_empty(), "seed {seed} no ticks: {bad:?}");
    }
    println!("fuzz: {n} random sequences, {runs} tick-schedule runs (periods 7/250/997/3001/150000 ms at two phases each), all equal to the no-tick run; invariants held");
    println!("fuzz (service, whole-step lock + lazy snapshot): {svc_runs} runs, {svc_subs} subscribers, every snapshot plus its later events equals the engine's open set");
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("fuzz") { fuzz(3000); return; }
    let c = 'a';
    let (a, b) = (0u8, 1u8);
    let mut all: Vec<(&str, u64, u64, Vec<Ev>, u64, bool, u64)> = Vec::new(); // name, hold, max, events, end, phase-independent?
    let s = |k: u8, src: u8, st: St| Sig(c, k, src, st);
    // S1 flap: stop at 1000, active at 3000 (merges), stop at 4000 -> one event ended 4000.
    all.push(("S1 flap merges", 5000, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, a, Inactive)), (3000, None, s(1, a, Active)), (4000, None, s(1, a, Inactive))], 20_000, true, BURST));
    // S1b boundary: Active at 8,999 merges, Active at 9,000 (== deadline) is a new event, with no tick between.
    all.push(("S1b hold boundary", 5000, 600_000, vec![(0, None, s(1, a, Active)), (4000, None, s(1, a, Inactive)), (8999, None, s(1, a, Active)), (9000, None, s(1, a, Inactive)), (14_000, None, s(1, a, Active))], 30_000, true, BURST));
    all.push(("S2 two sources", 5000, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, b, Active)), (2000, None, s(1, a, Inactive)), (61_000, None, s(1, b, Inactive))], 100_000, true, BURST));
    all.push(("S3 per-source latch", 5000, 600_000, vec![(0, None, s(1, a, Active)), (600_000, None, Tick), (700_000, None, s(1, b, Active)), (710_000, None, s(1, a, Active)), (720_000, None, s(1, a, Inactive)), (730_000, None, s(1, a, Active))], 800_000, true, BURST));
    all.push(("S3b max during hold", 5000, 600_000, vec![(0, None, s(1, a, Active)), (598_000, None, s(1, a, Inactive)), (602_000, None, s(1, a, Active))], 700_000, true, BURST));
    all.push(("S4 lost closes", 5000, 600_000, vec![(0, None, s(1, a, Active)), (2000, None, Lost(c, a))], 10_000, true, BURST));
    all.push(("S4b lost keeps other source", 5000, 600_000, vec![(0, None, s(1, a, Active)), (0, None, s(1, b, Active)), (2000, None, Lost(c, a))], 10_000, true, BURST));
    all.push(("S4c lost during hold is a no-op", 5000, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, a, Inactive)), (2000, None, Lost(c, a))], 10_000, true, BURST));
    all.push(("S5 forward wall step", 5000, 600_000, vec![(0, None, s(1, a, Active)), (10_000, Some(7_200_000), s(1, a, Inactive))], 20_000, true, BURST));
    all.push(("S5b backward wall step", 5000, 600_000, vec![(5000, Some(5000), s(1, a, Active)), (6000, Some(1000), s(1, a, Inactive))], 20_000, true, BURST));
    all.push(("S6 stray stop", 5000, 600_000, vec![(0, None, s(1, a, Inactive))], 10_000, true, BURST));
    all.push(("S7 hold=0 never merges", 0, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, a, Inactive)), (1000, None, s(1, a, Active)), (1001, None, s(1, a, Inactive)), (1002, None, s(1, a, Active))], 10_000, true, BURST));
    all.push(("S12 reconnect inside hold re-joins", 5000, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, a, Inactive)), (1500, None, Lost(c, a)), (2000, None, s(1, a, Active)), (3000, None, s(1, a, Inactive))], 20_000, true, BURST));
    // S10: 11 quick motion events exhaust the motion bucket (burst 10); the 11th Active is deferred, not dropped; person has its own bucket.
    let mut ev10: Vec<Ev> = Vec::new();
    for i in 0..11u64 { ev10.push((i * 100, None, s(1, a, Active))); ev10.push((i * 100 + 50, None, s(1, a, Inactive))); }
    ev10.push((1500, None, s(2, a, Active)));
    ev10.sort_by_key(|e| e.0);
    all.push(("S10/S13 per-kind bucket, deferred open", 0, 600_000, ev10, 20_000, true, BURST));
    all.push(("S3c latched source cannot reopen", 5000, 600_000, vec![(0, None, s(1, a, Active)), (610_000, None, s(1, a, Active))], 650_000, true, BURST));
    // Round 4: deferred opens (adversary A1 to A3). Ten quick events exhaust the bucket (hold 0), then the 11th is deferred.
    let mut ex: Vec<Ev> = Vec::new();
    for i in 0..10u64 { ex.push((i * 100, None, s(1, a, Active))); ex.push((i * 100 + 50, None, s(1, a, Inactive))); }
    let with = |extra: &[Ev]| { let mut v = ex.clone(); v.extend_from_slice(extra); v };
    all.push(("A1 deferred open keeps original start and max_open", 0, 600_000, with(&[(1000, None, s(1, a, Active))]), 700_000, true, BURST));
    all.push(("A2 hold 0: activities in a pending queue never merge", 0, 600_000, with(&[(1000, None, s(1, a, Active)), (1050, None, s(1, a, Inactive)), (1100, None, s(1, a, Active)), (1150, None, s(1, a, Inactive))]), 30_000, true, BURST));
    all.push(("A2b pending flap merges inside the hold, not after", 5000, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, a, Inactive)), (7000, None, s(1, a, Active)), (7500, None, s(1, a, Inactive)), (9000, None, s(1, a, Active)), (9500, None, s(1, a, Inactive)), (15_000, None, s(1, a, Active)), (15_500, None, s(1, a, Inactive))], 40_000, true, 1));
    all.push(("A3 Lost on a pending open is source_lost", 0, 600_000, with(&[(1000, None, s(1, a, Active)), (2000, None, Lost(c, a))]), 30_000, true, BURST));
    all.push(("A3b Lost inside a recorded stop is a no-op", 0, 600_000, with(&[(1000, None, s(1, a, Active)), (1050, None, s(1, a, Inactive)), (2000, None, Lost(c, a))]), 30_000, true, BURST));
    // Round 4: the bucket must not depend on when expiry ran (reviewer's minimal case; max_open 30 s is below the configured minimum of 60 s on purpose: the engine takes it as a value).
    all.push(("R1 token bucket phase (burst 1, hold 1 s, max_open 30 s)", 1000, 30_000, vec![(21_567, None, s(1, a, Active)), (25_734, None, s(1, a, Inactive)), (29_494, None, s(1, b, Active)), (29_816, None, s(1, b, Inactive)), (37_230, None, s(1, a, Active)), (44_529, None, s(1, b, Active))], 100_000, true, 1));
    // G1: bucket tokens survive a long gap: three opens, one deferred (drained at its own token time, 10,000), 100 s of silence, three more events.
    let mut g1: Vec<Ev> = Vec::new();
    for t in [0u64, 100, 200, 300, 100_300, 100_400, 100_500] { g1.push((t, None, s(1, a, Active))); g1.push((t + 50, None, s(1, a, Inactive))); }
    all.push(("G1 tokens kept across a long gap", 0, 600_000, g1, 200_000, true, 3));
    // S3d: the hold deadline and the max_open deadline of one key coincide (600,000): stopped, no latch; the next Active opens.
    all.push(("S3d coinciding hold and max_open deadlines", 5000, 600_000, vec![(0, None, s(1, a, Active)), (595_000, None, s(1, a, Inactive)), (601_000, None, s(1, a, Active))], 700_000, true, BURST));
    // B1: a full bucket earns no credit for idle time: after 60 s idle, burst 2 allows exactly 2 immediate opens.
    all.push(("B1 idle time earns no credit beyond the burst", 0, 600_000, vec![(60_000, None, s(1, a, Active)), (60_050, None, s(1, a, Inactive)), (60_100, None, s(1, a, Active)), (60_150, None, s(1, a, Inactive)), (60_200, None, s(1, a, Active)), (60_250, None, s(1, a, Inactive))], 200_000, true, 2));
    // S15: the end time saturates at the largest UnixMs (a start 1 s before the end of 2099, max_open fires).
    all.push(("S15 end time saturates at the largest UnixMs", 5000, 600_000, vec![(0, Some(MAX_WALL - T0 - 1000), s(1, a, Active))], 700_000, true, BURST));
    // Phase independence: every scenario under four tick schedules gives the same normalised records.
    for (name, hold, max, evs, end, indep, burst) in &all {
        let base = norm(run(*hold, *max, *burst, evs, None, *end));
        if *indep { for p in [1u64, 7, 250, 997] { assert_eq!(base, norm(run(*hold, *max, *burst, evs, Some(p), *end)), "{name} differs at tick period {p}"); } }
        println!("{name}: phase independent (periods none/1/7/250/997)");
    }
    let r = |n: usize| { let (_, h, m, e, end, _, b) = &all[n]; run(*h, *m, *b, e, None, *end) };
    let v = r(0); assert_eq!(opened(&v), 1); assert_eq!(closed(&v), vec![(4000, Reason::Stopped)]);
    let v = r(1); assert_eq!(opened(&v), 2); assert_eq!(closed(&v), vec![(9000, Reason::Stopped)]);
    let v = r(2); assert_eq!(v.iter().map(|x| (x.change, x.srcs)).collect::<Vec<_>>(), vec![("opened", 1), ("updated", 3), ("closed", 3)]); assert_eq!(closed(&v), vec![(61_000, Reason::Stopped)]);
    let v = r(3); assert_eq!(closed(&v)[0], (600_000, Reason::MaxDuration)); assert_eq!(opened(&v), 2); // B opens a new event; A's re-Active is ignored; A joins after its edge
    assert!(v.iter().any(|x| x.change == "updated" && x.srcs == 3));
    let v = r(4); assert_eq!(closed(&v), vec![(598_000, Reason::Stopped)]); assert_eq!(opened(&v), 2); // no latch: the later Active opens
    let v = r(5); assert_eq!(closed(&v), vec![(2000, Reason::SourceLost)]);
    let v = r(6); assert_eq!(opened(&v), 1); assert!(closed(&v).is_empty());
    let v = r(7); assert_eq!(closed(&v), vec![(1000, Reason::Stopped)]);
    let v = r(8); assert_eq!(closed(&v), vec![(3_600_000, Reason::Stopped)]);
    let v = r(9); assert_eq!(closed(&v), vec![(5000, Reason::Stopped)]); // ended == started, never before
    assert!(r(10).is_empty());
    let v = r(11); assert_eq!(opened(&v), 3);
    let v = r(12); assert_eq!(opened(&v), 1); assert_eq!(closed(&v), vec![(3000, Reason::Stopped)]); // re-joined, no second Opened, no token
    let v = r(13);
    assert_eq!(v.iter().filter(|x| x.kind == 1 && x.change == "opened").count(), 11, "11th motion is opened once a token returns");
    assert_eq!(v.iter().filter(|x| x.kind == 2 && x.change == "opened").count(), 1);
    let late = v.iter().find(|x| x.kind == 1 && x.change == "opened" && x.start == T0 + 1000).expect("deferred open keeps its original start");
    let _ = late;
    // Before the token returns (end = 9,999) the 11th is still pending, not dropped.
    let (_, h, m, e, _, _, b) = &all[13]; let early = run(*h, *m, *b, e, None, 9_999); assert_eq!(early.iter().filter(|x| x.kind == 1 && x.change == "opened").count(), 10);
    let v = r(14); assert_eq!(opened(&v), 1); assert_eq!(closed(&v), vec![(600_000, Reason::MaxDuration)]); // the latch keeps A from reopening
    println!("S3c: a latched source's repeated Active does not reopen: ok");
    let starts = |v: &[Rec]| v.iter().filter(|x| x.change == "opened").map(|x| x.start - T0).collect::<Vec<_>>();
    // A1: the deferred open starts at its ORIGINAL arrival (1,000) and max_open counts from it: closed at 601,000, not 610,000.
    let v = r(15); assert_eq!(opened(&v), 11); assert_eq!(*starts(&v).last().unwrap(), 1000); assert_eq!(closed(&v).last(), Some(&(601_000, Reason::MaxDuration)));
    println!("A1: deferred open started at its original arrival, max_open from it (closed at 601,000), at every tick phase");
    // A2: hold 0, two activities queued behind the empty bucket: two events, never merged.
    let v = r(16); let st = starts(&v); assert_eq!(opened(&v), 12); assert_eq!(&st[10..], &[1000, 1100]); assert_eq!(&closed(&v)[10..], &[(1050, Reason::Stopped), (1150, Reason::Stopped)]);
    println!("A2: hold 0 queues two pending entries and opens two events (no merge)");
    // A2b: burst 1, hold 5 s: an Active 1.5 s after the recorded stop merges (7,000..9,500 is one event); one 5.5 s after is a new activity.
    let v = r(17); assert_eq!(starts(&v), vec![0, 7000, 15_000]); assert_eq!(closed(&v), vec![(1000, Reason::Stopped), (9500, Reason::Stopped), (15_500, Reason::Stopped)]);
    let v = r(20); println!("R1: {} records, equal at every tick phase", v.len());
    let v = r(22); assert_eq!(closed(&v)[0], (595_000, Reason::Stopped)); assert_eq!(opened(&v), 2); println!("S3d: coinciding hold and max_open deadlines close as stopped, no latch, the next Active opens");
    // G1 at 100,600 (no later input): the deferred open was drained at its own token time 10,000, so the bucket refilled to 3 over the gap and all three late events opened at once.
    let (_, h, m, e, _, _, b) = &all[21]; let early = run(*h, *m, *b, e, None, 100_600); assert_eq!(opened(&early), 7, "G1: tokens lost across the gap");
    let (_, h, m, e, _, _, b) = &all[23]; let early = run(*h, *m, *b, e, None, 60_300); assert_eq!(opened(&early), 2, "B1: idle time earned credit"); assert_eq!(opened(&run(*h, *m, *b, e, None, 200_000)), 3);
    let v = r(24); assert_eq!(closed(&v), vec![(MAX_WALL - T0, Reason::MaxDuration)]); println!("S15: end time saturates at the largest UnixMs ({}), no overflow", MAX_WALL);
    println!("B1: exactly 2 opened at once after a 60 s idle, the third at its token time");
    println!("G1: 7 opened by 100,600: the long gap lost no tokens");
    println!("A2b: pending flap merges inside the hold, a later Active is a new activity");
    // A3: Lost on a pending open without a recorded stop: source_lost at the Lost wall time.
    let v = r(18); assert_eq!(*starts(&v).last().unwrap(), 1000); assert_eq!(closed(&v).last(), Some(&(2000, Reason::SourceLost)));
    let v = r(19); assert_eq!(closed(&v).last(), Some(&(1050, Reason::Stopped)));
    println!("A3: Lost on a pending open is source_lost; A3b: Lost inside a recorded stop is a no-op (stopped)");
    // A4: the largest single step. 26 cameras x 8 kinds = 208 keys, each with 4 pending entries behind an empty bucket (burst 4) and 4 tokens back at once.
    let mut e = Eng::with_burst(0, 600_000, 4); let mut o = Vec::new(); let mut w = 0u64;
    for cam in 'a'..='z' { for kind in 1..=8u8 { for _ in 0..8 { e.step(Sig(cam, kind, 0, Active), T0 + w as i64, w, &mut o); w += 1; e.step(Sig(cam, kind, 0, Inactive), T0 + w as i64, w, &mut o); w += 1; } } }
    o.clear(); let keys = 26 * 8; e.step(Tick, T0 + 50_000, 50_000, &mut o);
    assert!(o.len() <= 8 * keys + 8); assert_eq!(o.len(), 8 * keys); println!("A4: one step emitted {} transitions for {} keys ({} per key; bound 8 x keys + 8)", o.len(), keys, o.len() / keys);
    println!("S10/S13: 10 opened at once, 11th deferred until a token returned at 10,000 ms, original start kept, person unaffected");
    // S8 out-of-order mono: a late input counts as arriving at the last mono.
    let mut e = Eng::new(5000, 600_000); let mut o = Vec::new();
    e.step(s(1, a, Active), T0, 0, &mut o); e.step(s(1, a, Inactive), T0 + 1000, 1000, &mut o);
    e.step(Tick, T0 + 7000, 7000, &mut o); e.step(s(1, a, Active), T0 + 7100, 3000, &mut o); // queued behind the tick, mono 3000
    assert_eq!(opened(&o), 2); assert_eq!(closed(&o), vec![(1000, Reason::Stopped)]); println!("S8 late input is treated as arriving at the last mono: ok");
    // S8b a late Inactive (mono 3000 after 7000) starts its hold at the last mono: deadline 12,000, not 8,000.
    let mut e = Eng::new(5000, 600_000); let mut o = Vec::new();
    e.step(s(1, a, Active), T0, 0, &mut o); e.step(Tick, T0 + 7000, 7000, &mut o); e.step(s(1, a, Inactive), T0 + 7100, 3000, &mut o); e.step(Tick, T0 + 9000, 9000, &mut o);
    assert!(closed(&o).is_empty()); e.step(Tick, T0 + 12_000, 12_000, &mut o); assert_eq!(closed(&o), vec![(7100, Reason::Stopped)]); println!("S8b late Inactive holds from the last mono: ok");
    // S9 saturating mono arithmetic: no panic near u64::MAX.
    let mut e = Eng::new(5000, 600_000); let mut o = Vec::new();
    e.step(s(1, a, Active), T0, u64::MAX - 5, &mut o); e.step(s(1, a, Inactive), T0 + 1, u64::MAX - 4, &mut o); e.step(Tick, T0 + 2, u64::MAX, &mut o);
    assert_eq!(closed(&o), vec![(1, Reason::Stopped)]); println!("S9 mono near u64::MAX saturates, closes, does not panic: ok");
    // S14 shutdown
    let mut e = Eng::new(5000, 600_000); let mut o = Vec::new();
    e.step(s(1, a, Active), T0, 0, &mut o); e.step(Shutdown, T0 + 500, 500, &mut o); assert_eq!(closed(&o), vec![(500, Reason::Restart)]);
    println!("S14 shutdown closes as restart: ok");
    // ---- W13 (amendment #390): a subscriber that arrives in the middle of a step ----
    // hold 0, max_open 5,000, burst 1. Motion A active at 0 (closes by max_open at 5,000). Person A: active 0 (opens, takes the one
    // token), inactive 1 (closes), active 2 (pending, token due at 10,000). One tick at 12,000 is one step: Closed(motion) at 5,000, then
    // Opened(person) at 10,000 and Closed(person) by its own max_open (counted from its original mono 2): three transitions, the round-5
    // example (a close followed by a deferred open) inside one step; the input at 3 is an `Updated`, so a snapshot that misses it is caught.
    let w13: Vec<Ev> = vec![(0, None, Sig(c, 1, a, Active)), (0, None, Sig(c, 2, a, Active)), (1, None, Sig(c, 2, a, Inactive)), (2, None, Sig(c, 2, a, Active)), (3, None, Sig(c, 1, 1u8, Active))]; // the last input is an Updated (source B joins motion)
    let mut o = Vec::new(); let mut e = Eng::with_burst(0, 5000, 1); for (m, w, i) in &w13 { e.step(*i, T0 + w.unwrap_or(*m as i64), *m, &mut o); } let n0 = o.len(); e.step(Tick, T0 + 12_000, 12_000, &mut o);
    assert_eq!(o[n0..].iter().map(|r| (r.cam, r.kind, r.change)).collect::<Vec<_>>(), vec![('a', 1, "closed"), ('a', 2, "opened"), ('a', 2, "closed")], "W13 needs a close and a deferred open in one step");
    for (mode, must_fail) in [(Mode::New, false), (Mode::Old, true), (Mode::NewNoDirty, true), (Mode::NewNoDirtyOnUpdate, true)] {
        let (mid, n, bad) = svc_run(0, 5000, 1, &w13, None, None, 0, 12_000, mode);
        assert_eq!(!bad.is_empty(), must_fail, "W13 {mode:?}: {bad:?}");
        println!("W13 {mode:?}: {n} subscribers ({mid} served mid-step), {} violations{}", bad.len(), bad.first().map(|b| format!(" e.g. {b}")).unwrap_or_default());
    }
    // every phase-independent scenario under five tick schedules, with a subscriber before every transition
    let mut total = (0usize, 0usize);
    for (name, hold, max, evs, end, indep, burst) in &all {
        if !*indep { continue; }
        for p in [None, Some(1u64), Some(7), Some(250), Some(997)] {
            let (_, n, bad) = svc_run(*hold, *max, *burst, evs, p, p, u64::MAX, *end, Mode::New); assert!(bad.is_empty(), "{name} {p:?}: {bad:?}"); total.0 += n; total.1 += 1;
        }
    }
    println!("W13 all scenarios: {} runs (25 scenarios x 5 tick schedules), {} subscribers, every snapshot plus its later events equals the engine's open set", total.1, total.0);
    let (_, _, bad) = svc_run(0, 600_000, 10, &all[13].3, None, None, 0, all[13].4, Mode::Old); println!("S10/S13 with the round-5 design: {} violation(s)", bad.len());
}
```

### C. M3: schema and query probe (`schema.py`)

```python
import sqlite3
c = sqlite3.connect(':memory:'); print('sqlite', sqlite3.sqlite_version)
c.executescript('''
CREATE TABLE segments (id INTEGER PRIMARY KEY AUTOINCREMENT, camera_id TEXT NOT NULL, started_at_ms INTEGER NOT NULL, ended_at_ms INTEGER NOT NULL) STRICT;
CREATE UNIQUE INDEX segments_camera_start ON segments (camera_id, started_at_ms);
CREATE TABLE events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  camera_id TEXT NOT NULL CHECK (length(camera_id) BETWEEN 1 AND 32),
  kind INTEGER NOT NULL CHECK (kind BETWEEN 1 AND 8),
  sources INTEGER NOT NULL CHECK (sources BETWEEN 1 AND 15),
  started_at_ms INTEGER NOT NULL CHECK (started_at_ms BETWEEN 946684800000 AND 4102444799999),
  ended_at_ms INTEGER,
  end_reason INTEGER CHECK (end_reason IS NULL OR end_reason BETWEEN 1 AND 5),
  updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms BETWEEN started_at_ms AND 4102444799999),
  CHECK ((ended_at_ms IS NULL) = (end_reason IS NULL)),
  CHECK (ended_at_ms IS NULL OR ended_at_ms - started_at_ms BETWEEN 0 AND 3600000)
) STRICT;
CREATE INDEX events_camera_start ON events (camera_id, started_at_ms, id);
CREATE INDEX events_start        ON events (started_at_ms, id);
CREATE INDEX events_open         ON events (camera_id) WHERE ended_at_ms IS NULL;
''')
T = 1_700_000_000_000
def ex(sql, *a): return c.execute(sql, a)
def ok(sql, *a):
    try: c.execute(sql, a); return 'accepted'
    except sqlite3.IntegrityError as e: return 'rejected: ' + str(e)[:55]
ins = 'INSERT INTO events(camera_id,kind,sources,started_at_ms,ended_at_ms,end_reason,updated_at_ms) VALUES (?,?,?,?,?,?,?)'
print('valid closed       ', ok(ins, 'cam-a', 1, 3, T, T+4000, 1, T+4000))
print('kind 9             ', ok(ins, 'cam-a', 9, 1, T, None, None, T))
print('sources 0          ', ok(ins, 'cam-a', 1, 0, T, None, None, T))
print('ended w/o reason   ', ok(ins, 'cam-a', 1, 1, T, T+1, None, T))
print('ended < started    ', ok(ins, 'cam-a', 1, 1, T, T-1, 1, T))
print('duration 2 h       ', ok(ins, 'cam-a', 1, 1, T, T+7_200_000, 2, T))
print('end_reason 5       ', ok(ins, 'cam-a', 1, 1, T, T+1, 5, T+1))
print('end_reason 6       ', ok(ins, 'cam-a', 1, 1, T, T+1, 6, T+1))
print('updated < started  ', ok(ins, 'cam-a', 1, 1, T, None, None, T-1), '(the raw backward-step case the writer must clamp)')
c.execute('DELETE FROM events')
UP = '''INSERT INTO events(id,camera_id,kind,sources,started_at_ms,ended_at_ms,end_reason,updated_at_ms) VALUES (:id,:c,:k,:s,:st,:en,:r,MAX(:u,:st))
ON CONFLICT(id) DO UPDATE SET sources = sources | excluded.sources, ended_at_ms = excluded.ended_at_ms, end_reason = excluded.end_reason,
  updated_at_ms = MAX(events.updated_at_ms, excluded.updated_at_ms) WHERE events.ended_at_ms IS NULL'''
def up(**kw):
    d = dict(id=1, c='cam-a', k=1, s=1, st=T, en=None, r=None, u=T); d.update(kw); c.execute(UP, d)
def row(): return c.execute('select sources,ended_at_ms is null,end_reason,updated_at_ms-?  from events where id=1', (T,)).fetchone()
up(); print('open               ', row())
up(s=2, u=T+1000); print('updated (merge)    ', row(), '(sources OR-ed)')
up(en=T+5000, r=1, u=T+5000); print('closed             ', row())
up(); up(s=4, u=T+6000); print('stale Opened/Updated after close ->', row(), '(unchanged: the write is refused)')
up(en=T+9000, r=1); print('second close       ', row(), '(unchanged: never overwrite a non-NULL end)')
up(id=2, st=T+50_000, u=T+10_000); print('backward-step apply: updated_at - started_at =', c.execute('select updated_at_ms-started_at_ms from events where id=2').fetchone()[0], '(MAX clamps; no CHECK failure)')
up(id=3, en=T+3000, r=5, u=T+3000); up(id=3, en=T+3500, r=1, u=T+3500); print('abandoned then real close: reason', c.execute('select end_reason from events where id=3').fetchone()[0], '(real close refused; the sweep only touches rows absent from the queue)')
c.execute('DELETE FROM events')
# per-camera cap with one flooding and one quiet camera
for i in range(500): ex(ins, 'cam-x', 1, 1, T+i*10_000, T+i*10_000+1000, 1, T+i*10_000+1000)
for i in range(5):   ex(ins, 'cam-y', 2, 1, T+i*10_000, T+i*10_000+1000, 1, T+i*10_000+1000)
cap = '''DELETE FROM events WHERE id IN (SELECT id FROM events WHERE camera_id = ? AND ended_at_ms IS NOT NULL ORDER BY started_at_ms DESC, id DESC LIMIT -1 OFFSET ?)'''
print('cap plan:'); [print('   ', r[3]) for r in c.execute('EXPLAIN QUERY PLAN ' + cap, ('cam-x', 100))]
n = ex(cap, 'cam-x', 100).rowcount; ex(cap, 'cam-y', 100)
print('cap 100: flooding camera trimmed by', n, '; remaining', c.execute('select camera_id,count(*) from events group by 1 order by 1').fetchall(), '(quiet camera untouched)')
print('oldest kept for cam-x is the', c.execute('select count(*) from events where camera_id="cam-x" and started_at_ms >= ?', (T+400*10_000,)).fetchone()[0], 'newest rows (all 100 are the newest)')
print('cameras with rows plan:'); [print('   ', r[3]) for r in c.execute('EXPLAIN QUERY PLAN SELECT DISTINCT camera_id FROM events')]
# retention rules 1 and 2 against segments
c.execute('DELETE FROM events')
for cam in ('cam-a',):
    ex('INSERT INTO segments(camera_id,started_at_ms,ended_at_ms) VALUES (?,?,?)', cam, T+100_000_000, T+100_060_000)
    ex('INSERT INTO segments(camera_id,started_at_ms,ended_at_ms) VALUES (?,?,?)', cam, T+4_000_000_000, T+4_000_060_000)
for st, name in ((T, 'before oldest segment'), (T+100_000_000, 'inside recorded span'), (T+3_000_000_000, 'inside the recorded span')): ex(ins, 'cam-a', 1, 1, st, st+1000, 1, st+1000)
ex(ins, 'cam-a', 1, 1, T+10_000, None, None, T+10_000); ex(ins, 'cam-b', 1, 1, T, T+1000, 1, T+1000)
r1 = 'DELETE FROM events WHERE ended_at_ms IS NOT NULL AND ended_at_ms < (SELECT MIN(s.started_at_ms) FROM segments s WHERE s.camera_id = events.camera_id)'
print('rule 1 removed', c.execute(r1).rowcount, '(closed, before the oldest segment; the open event and cam-b without segments are kept)')
print('left', c.execute('select camera_id, kind, ended_at_ms is null from events order by id').fetchall())
# global backstop: above BACKSTOP closed rows, delete from the camera holding the most rows first
c.execute('DELETE FROM events')
for i in range(400): ex(ins, 'cam-x', 1, 1, T+i*10_000, T+i*10_000+1000, 1, T+i*10_000+1000)
for i in range(50):  ex(ins, 'cam-y', 2, 1, T+i*10_000, T+i*10_000+1000, 1, T+i*10_000+1000)
BACKSTOP = 300
big = '''DELETE FROM events WHERE id IN (SELECT id FROM events WHERE ended_at_ms IS NOT NULL AND camera_id = (SELECT camera_id FROM events WHERE ended_at_ms IS NOT NULL GROUP BY camera_id ORDER BY COUNT(*) DESC, camera_id LIMIT 1) ORDER BY started_at_ms, id LIMIT ?)'''
while c.execute('select count(*) from events where ended_at_ms is not null').fetchone()[0] > BACKSTOP:
    over = c.execute('select count(*) from events where ended_at_ms is not null').fetchone()[0] - BACKSTOP
    ex(big, min(over, 1000))
print('backstop 300: remaining', c.execute('select camera_id,count(*) from events group by 1 order by 1').fetchall(), '(the largest camera paid; the small one kept all 50)')
print('overlap list plan (lower bound started_at >= from - 3_600_000):')
for r in c.execute('EXPLAIN QUERY PLAN SELECT * FROM events WHERE camera_id=? AND started_at_ms >= ? AND started_at_ms < ? AND (ended_at_ms IS NULL OR ended_at_ms > ?) ORDER BY started_at_ms DESC, id DESC LIMIT 100', ('cam-a', T-3_600_000, T+1, T)): print('   ', r[3])
print('sweep plan:'); [print('   ', r[3]) for r in c.execute('EXPLAIN QUERY PLAN SELECT id FROM events WHERE ended_at_ms IS NULL AND updated_at_ms < ?', (T,))]
```

### D. M5: backstop prune and writer throughput (`bench.py`)

```python
# ADR 0007 M5 (round 5): backstop prune and writer throughput at MAX_CAMERAS scale. Synthetic rows only.
# Run: python3 -I bench.py <dir> [rows per delete statement] [wal_autocheckpoint pages; 0 = off]
# Rows are loaded in TIME ORDER across cameras (the production layout: rows of all cameras interleave by start time).
import sqlite3, time, os, sys, statistics
d = sys.argv[1]; path = os.path.join(d, 'bench.db')
db = sqlite3.connect(path, isolation_level=None)
AUTOCKPT = int(sys.argv[3]) if len(sys.argv) > 3 else 0
db.execute('PRAGMA journal_mode=WAL'); db.execute('PRAGMA synchronous=FULL'); db.execute(f'PRAGMA wal_autocheckpoint={AUTOCKPT}')
print('sqlite', sqlite3.sqlite_version, f'| journal_mode=WAL synchronous=FULL wal_autocheckpoint={AUTOCKPT} | file DB on a real disk (ext4)')
db.executescript('''
CREATE TABLE events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  camera_id TEXT NOT NULL CHECK (length(camera_id) BETWEEN 1 AND 32),
  kind INTEGER NOT NULL CHECK (kind BETWEEN 1 AND 8),
  sources INTEGER NOT NULL CHECK (sources BETWEEN 1 AND 15),
  started_at_ms INTEGER NOT NULL CHECK (started_at_ms BETWEEN 946684800000 AND 4102444799999),
  ended_at_ms INTEGER,
  end_reason INTEGER CHECK (end_reason IS NULL OR end_reason BETWEEN 1 AND 5),
  updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms BETWEEN started_at_ms AND 4102444799999),
  CHECK ((ended_at_ms IS NULL) = (end_reason IS NULL)),
  CHECK (ended_at_ms IS NULL OR ended_at_ms - started_at_ms BETWEEN 0 AND 3600000)
) STRICT;
CREATE INDEX events_camera_start ON events (camera_id, started_at_ms, id);
CREATE INDEX events_start        ON events (started_at_ms, id);
CREATE INDEX events_open         ON events (camera_id) WHERE ended_at_ms IS NULL;
''')
T = 1_700_000_000_000; N = 1_050_000; CAMS = 1024
cams = ['cam-%04d' % i for i in range(CAMS)]
t = time.time(); db.execute('BEGIN')
n0 = 20_000; rest = (N - n0) // (CAMS - 1)
rows = []
for ci, c in enumerate(cams):
    cnt = n0 if ci == 0 else rest
    for j in range(cnt):
        st = T + (j * CAMS + ci) * 1000
        rows.append((c, 1 + j % 8, 1, st, st + 500, 1, st + 500))
rows.sort(key=lambda r: r[3])   # time order across cameras, as written in production
db.executemany('INSERT INTO events(camera_id,kind,sources,started_at_ms,ended_at_ms,end_reason,updated_at_ms) VALUES (?,?,?,?,?,?,?)', rows)
db.execute('COMMIT'); total = db.execute('select count(*) from events').fetchone()[0]
print(f'loaded {total} rows over {CAMS} cameras (camera 0 has {n0}, the others {rest}) in {time.time()-t:.1f} s; db {os.path.getsize(path)/1e6:.0f} MB')
def ckpt(label):
    t = time.perf_counter(); r = db.execute('PRAGMA wal_checkpoint(PASSIVE)').fetchone(); ms = (time.perf_counter() - t) * 1000
    print(f'{label}: PASSIVE checkpoint {ms:.0f} ms (busy={r[0]}, wal pages={r[1]}, checkpointed={r[2]})')
ckpt('after load')
def timeit(label, sql, args=(), n=5):
    ts = []
    for _ in range(n):
        t = time.perf_counter(); r = db.execute(sql, args).fetchall(); ts.append((time.perf_counter() - t) * 1000)
    print(f'{label}: median {statistics.median(ts):.1f} ms (n={n})'); return r
print('plan: ', db.execute('EXPLAIN QUERY PLAN SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id').fetchall()[0][3])
timeit('A  counts by GROUP BY over the covering index (no ended filter)', 'SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id')
print('plan: ', db.execute('EXPLAIN QUERY PLAN SELECT camera_id, COUNT(*) FROM events WHERE ended_at_ms IS NOT NULL GROUP BY camera_id').fetchall()[0][3])
timeit('A2 same with the ended filter (the round-3 shape)', 'SELECT camera_id, COUNT(*) FROM events WHERE ended_at_ms IS NOT NULL GROUP BY camera_id', n=3)
timeit('A3 SELECT COUNT(*) FROM events', 'SELECT COUNT(*) FROM events')
# maintained counts table
db.executescript('''
CREATE TABLE event_counts (camera_id TEXT PRIMARY KEY, n INTEGER NOT NULL CHECK (n >= 0)) STRICT, WITHOUT ROWID;  -- the delete trigger saturates at 0, so the CHECK can never fail a delete
INSERT INTO event_counts SELECT camera_id, COUNT(*) FROM events GROUP BY camera_id;
CREATE TRIGGER events_count_ins AFTER INSERT ON events BEGIN
  INSERT INTO event_counts(camera_id, n) VALUES (new.camera_id, 1) ON CONFLICT(camera_id) DO UPDATE SET n = n + 1; END;
CREATE TRIGGER events_count_del AFTER DELETE ON events BEGIN
  UPDATE event_counts SET n = MAX(n - 1, 0) WHERE camera_id = old.camera_id; END;
''')
timeit('B  counts from the maintained table (all cameras)', 'SELECT camera_id, n FROM event_counts')
timeit('B2 total from the maintained table', 'SELECT SUM(n) FROM event_counts')
# upsert path does not fire the INSERT trigger on the update branch
db.execute("INSERT INTO events(id,camera_id,kind,sources,started_at_ms,updated_at_ms) VALUES (9000000000,'cam-0001',1,1,?,?)", (T + 2_000_000_000_000, T + 2_000_000_000_000))
before = db.execute("select n from event_counts where camera_id='cam-0001'").fetchone()[0]
db.execute("INSERT INTO events(id,camera_id,kind,sources,started_at_ms,updated_at_ms) VALUES (9000000000,'cam-0001',1,1,?,?) ON CONFLICT(id) DO UPDATE SET sources = sources | excluded.sources WHERE events.ended_at_ms IS NULL", (T + 2_000_000_000_000, T + 2_000_000_000_000))
after = db.execute("select n from event_counts where camera_id='cam-0001'").fetchone()[0]
print(f'upsert conflict branch leaves the count alone: {before} -> {after}')
db.execute('DELETE FROM events WHERE id = 9000000000')
# writer throughput: per-apply transaction vs batches, synchronous=FULL, on the 1.05M-row table (trigger present)
UP = '''INSERT INTO events (id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms)
VALUES (:id, :c, :k, :s, :st, :en, :r, MAX(:u, :st))
ON CONFLICT(id) DO UPDATE SET sources = sources | excluded.sources, ended_at_ms = excluded.ended_at_ms, end_reason = excluded.end_reason,
  updated_at_ms = MAX(events.updated_at_ms, excluded.updated_at_ms) WHERE events.ended_at_ms IS NULL'''
base = 5_000_000_000; seq = [0]
def ops(k):
    out = []
    for _ in range(k):
        seq[0] += 1; i = base + seq[0]; st = T + 2e12 + seq[0] * 1000
        out.append(dict(id=i, c='cam-%04d' % (seq[0] % CAMS), k=1, s=1, st=int(st), en=None, r=None, u=int(st)))
    return out
def one_txn_each(k):
    o = ops(k); t = time.perf_counter()
    for x in o: db.execute('BEGIN'); db.execute(UP, x); db.execute('COMMIT')
    return k / (time.perf_counter() - t)
bt = []
def batched(k, size):
    o = ops(k); t = time.perf_counter()
    for a in range(0, k, size):
        t1 = time.perf_counter(); db.execute('BEGIN')
        for x in o[a:a + size]: db.execute(UP, x)
        db.execute('COMMIT'); bt.append((time.perf_counter() - t1) * 1000)
    return k / (time.perf_counter() - t)
print(f'writer, one transaction per apply (synchronous=FULL): {one_txn_each(300):.0f} applies/s')
print(f'writer, batches of 256 per transaction (synchronous=FULL): {batched(5120, 256):.0f} applies/s')
bt.sort(); print(f'  lock hold per 256-entry batch (BEGIN..COMMIT): median {statistics.median(bt):.1f} ms, p99 {bt[int(len(bt)*0.99)-1]:.1f} ms, max {bt[-1]:.1f} ms (n={len(bt)})')
ckpt('after writer test')
print(f'writer, batches of 32: {batched(1600, 32):.0f} applies/s')
# backstop plan: water-filling in memory from the counts, then per-camera indexed deletes of at most 1000 rows
BACK = 1_000_000; STMT = int(sys.argv[2]) if len(sys.argv) > 2 else 1000
def plan(counts, total, back):
    # lower the largest cameras toward the next largest until the total is at most `back`; returns {camera: rows to delete}
    cs = sorted(counts.items(), key=lambda kv: (-kv[1], kv[0])); cut = {}; over = total - back
    level = [n for _, n in cs]; k = 1
    while over > 0 and k <= len(cs):
        nxt = level[k] if k < len(cs) else 0
        room = (level[0] - nxt) * k if k == 1 else None
        cur = [level[i] - cut.get(cs[i][0], 0) for i in range(k)]
        drop = cur[0] - nxt; need = min(over, drop * k)
        per, extra = divmod(need, k)
        for i in range(k): cut[cs[i][0]] = cut.get(cs[i][0], 0) + per + (1 if i < extra else 0)
        over -= need; k += 1
    return cut
t = time.perf_counter(); counts = dict(db.execute('SELECT camera_id, n FROM event_counts WHERE n > 0').fetchall()); total = sum(counts.values())
cut = plan(counts, total, BACK); t_plan = (time.perf_counter() - t) * 1000
print(f'plan: total {total} -> backstop {BACK}: delete {sum(cut.values())} rows from {len(cut)} cameras ({t_plan:.1f} ms in memory); largest cut {max(cut.values())}')
DEL = '''DELETE FROM events WHERE id IN (SELECT id FROM events WHERE camera_id = ? AND ended_at_ms IS NOT NULL ORDER BY started_at_ms, id LIMIT ?)'''
print('delete plan:', [r[3] for r in db.execute('EXPLAIN QUERY PLAN ' + DEL, ('cam-0000', 1000))])
stmts = []; dexec = []; dcommit = []; t_all = time.perf_counter()
for c, n in cut.items():
    left = n
    while left > 0:
        k = min(left, STMT); t = time.perf_counter(); db.execute('BEGIN'); got = db.execute(DEL, (c, k)).rowcount; t2 = time.perf_counter(); db.execute('COMMIT'); t3 = time.perf_counter()
        stmts.append((t3 - t) * 1000); dexec.append((t2 - t) * 1000); dcommit.append((t3 - t2) * 1000); left -= got
        if got < k: break   # a statement that deletes fewer rows than its LIMIT (k) ends this camera's loop (amendment #390: it compared k with STMT before)
wall = time.perf_counter() - t_all; dels = sum(cut.values())
stmts.sort()
print(f'deleted {dels} rows in {len(stmts)} statements, {wall:.2f} s => {dels / wall:.0f} rows/s; per statement ({STMT} rows, incl. commit with synchronous=FULL and the count trigger): median {statistics.median(stmts):.1f} ms, p99 {stmts[int(len(stmts)*0.99)-1]:.1f} ms, max {stmts[-1]:.1f} ms')
ckpt('after the backstop run')
def pct(v): v = sorted(v); return f'median {statistics.median(v):.1f} p99 {v[int(len(v)*0.99)-1]:.1f} max {v[-1]:.1f} ms'
print(f'  split: DELETE execution {pct(dexec)}; COMMIT (fsync) {pct(dcommit)}')
# raw fsync floor: 1,000 tiny commits to a scratch table on the same disk
db.execute('CREATE TABLE IF NOT EXISTS fsync_probe (x INTEGER)'); fs = []
for i in range(1000):
    t = time.perf_counter(); db.execute('BEGIN'); db.execute('INSERT INTO fsync_probe VALUES (?)', (i,)); db.execute('COMMIT'); fs.append((time.perf_counter() - t) * 1000)
print(f'  fsync floor (1-row commit, same disk): {pct(fs)}')
print('counts after:', db.execute('select count(*), sum(n) from event_counts').fetchone(), '| events:', db.execute('select count(*) from events').fetchone()[0])
print('largest cameras after:', db.execute('select camera_id, n from event_counts order by n desc limit 3').fetchall())
```

### E. M6: snapshot path at 8,192 open events (`snap.rs`)

```rust
// ADR 0007 amendment #390: cost of the open-set snapshot path at 8,192 open events. std only, synthetic data.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
#[derive(Clone)]
struct Event { id: u64, camera: String, kind: u8, sources: u8, started_at: i64, ended_at: Option<i64>, end_reason: Option<u8>, truncated: bool }
fn ev(i: u64) -> Event { Event { id: i, camera: format!("cam-{:04}", i % 1024), kind: (i % 8) as u8 + 1, sources: 1, started_at: 1_700_000_000_000 + i as i64, ended_at: None, end_reason: None, truncated: false } }
struct Shared { open: BTreeMap<u64, Arc<Event>>, dirty: bool, snap: Arc<[Arc<Event>]> }
fn pct(v: &mut Vec<f64>) -> (f64, f64, f64) { v.sort_by(|a, b| a.partial_cmp(b).unwrap()); (v[v.len() / 2], v[v.len() * 99 / 100], v[v.len() - 1]) }
fn main() {
    const N: u64 = 8192; const R: usize = 2000;
    let mut by_val: BTreeMap<u64, Event> = (0..N).map(|i| (i, ev(i))).collect();
    let sh = Mutex::new(Shared { open: (0..N).map(|i| (i, Arc::new(ev(i)))).collect(), dirty: true, snap: Arc::from(Vec::new()) });
    // A. round-5 design: rebuild Arc<[Event]> (deep clone) once per step.
    let mut a = Vec::new();
    for r in 0..R { let t = Instant::now(); by_val.get_mut(&((r as u64) % N)).unwrap().sources |= 2; let s: Arc<[Event]> = by_val.values().cloned().collect::<Vec<_>>().into(); std::hint::black_box(&s); a.push(t.elapsed().as_nanos() as f64 / 1e3); }
    // B. per input, new design: update the map (new Arc<Event> for the changed key) under the lock, set `dirty`. No rebuild.
    let mut b = Vec::new();
    for r in 0..R * 50 { let t = Instant::now(); { let mut g = sh.lock().unwrap(); let k = (r as u64) % N; let mut e = (**g.open.get(&k).unwrap()).clone(); e.sources |= 2; g.open.insert(k, Arc::new(e)); g.dirty = true; } b.push(t.elapsed().as_nanos() as f64 / 1e3); }
    // C. subscribe when dirty: rebuild Arc<[Arc<Event>]> (pointer copies) under the lock.
    let mut c = Vec::new();
    for r in 0..R { let t = Instant::now(); { let mut g = sh.lock().unwrap(); let k = (r as u64) % N; let mut e = (**g.open.get(&k).unwrap()).clone(); e.truncated = !e.truncated; g.open.insert(k, Arc::new(e)); g.dirty = true; }
        let t2 = Instant::now(); let s = { let mut g = sh.lock().unwrap(); if g.dirty { g.snap = g.open.values().cloned().collect::<Vec<_>>().into(); g.dirty = false; } g.snap.clone() }; std::hint::black_box(&s); let _ = t; c.push(t2.elapsed().as_nanos() as f64 / 1e3); }
    // D. subscribe when clean: clone an Arc.
    let mut d = Vec::new();
    for _ in 0..R * 50 { let t = Instant::now(); let s = { let mut g = sh.lock().unwrap(); if g.dirty { g.snap = g.open.values().cloned().collect::<Vec<_>>().into(); g.dirty = false; } g.snap.clone() }; std::hint::black_box(&s); d.push(t.elapsed().as_nanos() as f64 / 1e3); }
    // E. subscribe when dirty, deep-clone variant (Arc<[Event]>), for comparison.
    let mut e2 = Vec::new();
    for r in 0..R { by_val.get_mut(&((r as u64) % N)).unwrap().sources |= 4; let t = Instant::now(); let s: Arc<[Event]> = by_val.values().cloned().collect::<Vec<_>>().into(); std::hint::black_box(&s); e2.push(t.elapsed().as_nanos() as f64 / 1e3); }
    for (n, v) in [("A round-5 rebuild per step, Arc<[Event]> deep clone", &mut a), ("B per input, new design (map update + dirty flag)", &mut b), ("C subscribe after a change, Arc<[Arc<Event>]> pointer rebuild", &mut c), ("D subscribe, nothing changed (Arc clone)", &mut d), ("E subscribe after a change, Arc<[Event]> deep clone", &mut e2)] {
        let (m, p, x) = pct(v); println!("{n}: median {m:.2} us, p99 {p:.2} us, max {x:.2} us (n={})", v.len()); }
}
```

### F. M7: WAL pages per commit (`walpages.py`)

```python
# ADR 0007 amendment #390: WAL pages written by one commit: a one-row insert vs a 250-row prune delete. Synthetic rows.
# Run: python3 -I walpages.py <dir>   (autocheckpoint off, so every page a commit appends to the WAL is counted)
import sqlite3, sys, os, random
d = sys.argv[1]; p = os.path.join(d, 'w.db')
db = sqlite3.connect(p, isolation_level=None); db.execute('PRAGMA journal_mode=WAL'); db.execute('PRAGMA synchronous=FULL'); db.execute('PRAGMA wal_autocheckpoint=0')
db.executescript('''CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, camera_id TEXT NOT NULL, kind INTEGER NOT NULL, sources INTEGER NOT NULL,
 started_at_ms INTEGER NOT NULL, ended_at_ms INTEGER, end_reason INTEGER, updated_at_ms INTEGER NOT NULL) STRICT;
CREATE INDEX events_camera_start ON events (camera_id, started_at_ms, id); CREATE INDEX events_start ON events (started_at_ms, id);
CREATE INDEX events_open ON events (camera_id) WHERE ended_at_ms IS NULL;
CREATE TABLE event_counts (camera_id TEXT PRIMARY KEY, n INTEGER NOT NULL CHECK (n >= 0)) STRICT, WITHOUT ROWID;
CREATE TRIGGER ci AFTER INSERT ON events BEGIN INSERT INTO event_counts VALUES (new.camera_id, 1) ON CONFLICT(camera_id) DO UPDATE SET n = n + 1; END;
CREATE TRIGGER cd AFTER DELETE ON events BEGIN UPDATE event_counts SET n = MAX(n - 1, 0) WHERE camera_id = old.camera_id; END;''')
t = 1_700_000_000_000; db.execute('BEGIN')
for i in range(300_000):   # time order across 1,024 cameras, as in M5
    t += 10; db.execute('INSERT INTO events (camera_id,kind,sources,started_at_ms,ended_at_ms,end_reason,updated_at_ms) VALUES (?,?,?,?,?,?,?)', (f'cam-{i % 1024:04d}', 1 + i % 8, 1, t, t + 5000, 1, t + 5000))
db.execute('COMMIT'); db.execute('PRAGMA wal_checkpoint(TRUNCATE)')
ps = db.execute('PRAGMA page_size').fetchone()[0]; wal = p + '-wal'
def pages(sql, args):
    a = os.path.getsize(wal); db.execute('BEGIN'); db.execute(sql, args); db.execute('COMMIT'); return (os.path.getsize(wal) - a) / (ps + 24)   # 24-byte frame header
ins = [pages('INSERT INTO events (camera_id,kind,sources,started_at_ms,ended_at_ms,end_reason,updated_at_ms) VALUES (?,?,?,?,?,?,?)', ('cam-0007', 1, 1, t + 99, None, None, t + 99)) for _ in range(20)]
DEL = 'DELETE FROM events WHERE id IN (SELECT id FROM events WHERE camera_id = ? AND ended_at_ms IS NOT NULL ORDER BY started_at_ms, id LIMIT ?)'
dl = [pages(DEL, (f'cam-{c:04d}', 250)) for c in range(20)]
one = [pages(DEL, (f'cam-{c:04d}', 1)) for c in range(100, 120)]
print(f'page size {ps}; WAL pages per commit: one-row insert median {sorted(ins)[10]:.0f} (min {min(ins):.0f}, max {max(ins):.0f}); 250-row delete median {sorted(dl)[10]:.0f} (min {min(dl):.0f}, max {max(dl):.0f}) = {sorted(dl)[10]/250:.2f} per row; one-row delete median {sorted(one)[10]:.0f}')
```
