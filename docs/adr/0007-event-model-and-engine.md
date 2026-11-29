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
  tokens keep working. **This ADR does not design that.** It requires only that the event WebSocket route authenticates through
  the same principal extractor as the REST routes, whatever credentials that extractor accepts (section 9).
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

Option 1, with the parameters below. The ticket's recommendation is followed except for five named deviations, each
argued where it occurs: the port is named `SignalSource` (section 2, a name clash); deadlines use the monotonic clock while
stored times use the wall clock (section 3); expired events are pruned by the events service's writer on its own timer
instead of by the storage tick (section 8); a data-relative **age rule** is added to the ticket's recording rule (section 8);
and the **row cap is per camera**, not global (section 8). The ticket's "publish on a bounded broadcast" is kept, with the
store decoupled from it by a write queue (section 6).

### 1. What an event is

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
    fn list(&self, f: &EventFilter, limit: usize, cursor: Option<&EventCursor>)
        -> impl Future<Output = Result<EventPage, EventListError>> + Send;
    fn get(&self, id: EventId) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send;
}
pub trait EventFeed {             // one subscriber's view of the live transitions; implemented by wardenlens-events
    fn recv(&mut self) -> impl Future<Output = Result<Transition, FeedError>> + Send;   // FeedError::{Lagged(n), Closed}
}
pub trait EventSubscribe { type Feed: EventFeed + Send; fn subscribe(&self) -> Subscription<Self::Feed>; }   // sync, no await
pub struct Subscription<F> { pub feed: F, pub seq: u64, pub open: Vec<Event> }   // open set and seq are consistent with feed
```

The error types follow ADR 0005's `SegmentListError` pattern (no row data in the text, SEC-6); the implementing ticket
adds a test per variant (P6). Core cannot name `tokio::sync::broadcast`, hence the `EventFeed` trait: the tokio type is
wrapped in the events crate and `api` only sees the trait, so handlers and the WebSocket task are testable with a fake
feed (ADR 0004 section 8, ARCH-3).

`EventSubscribe::subscribe` is a **synchronous** call that returns the receiver, the open-event snapshot and its `seq`
together under one `std::sync::Mutex` that the engine task also holds, briefly and never across an `.await`, when it
publishes (section 6), so a snapshot never misses a transition or repeats one (section 9).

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
  input at exactly the hold deadline sees the event already closed.
- **Stored end times do not depend on the processing instant.** A hold closes at the wall time of the stop that started it;
  a `max_duration` close ends at `started_at + max_open`; a `source_lost` close ends at the wall time of the `Lost` input;
  `Shutdown` at its own wall time.
- **Clamping.** `ended_at = max(end, started_at)`, then `min(that, started_at + 3,600,000 ms)`. The first bound keeps
  `ended >= started` after a backward wall step; the second keeps the stored duration within the CHECK after a forward step
  of hours. The stored duration of an event across a step is wrong by design and bounded; the monotonic deadline still
  closed it on time. `updated_at = max(at.wall, started_at)` wherever it is written (section 6), so a backward step cannot
  violate `updated_at >= started_at` (S5b is the engine side, W5 the store side).
- A wall time outside the year-2000 to 2099 range makes the signal unconstructable (`UnixMs::new` fails): the driver drops
  it and counts it, the same hold-off as ADR 0005 section 2.
- Events and recordings correlate by wall time only. A segment that starts at or before an event's `started_at` and ends
  after it contains the picture; no pre-roll is stored in the event (clips read earlier video from the recordings).

### 4. The engine (pure state machine)

```rust
pub struct Engine { /* policy + per-(camera, kind) state; no clock, no I/O */ }
pub enum EngineInput { Signal(RawSignal), Lost { camera, source, at }, Tick(Arrival), Shutdown(Arrival) }
impl Engine {
    pub fn new(policy: EnginePolicy, first_id: EventId) -> Self;
    pub fn step(&mut self, input: EngineInput, out: &mut Vec<Transition>);   // at most cameras x 8 transitions; never blocks
}
pub struct Transition { pub seq: u64, pub change: Change /* Opened|Updated|Closed */, pub event: Event }
```

`Transition` carries the **whole event** (self-contained for the store, the WebSocket and the tests). `seq` is a `u64`
counter from 1, reset at each process start. Within one step, transitions are produced in `(camera, kind)` order, so output
is deterministic.

**Policy (defaults and bounds; config keys in section 11).**

| parameter | default | bounds | meaning |
|---|---|---|---|
| `hold` | 5 s | 0 to 60 s | after the last active source of a key goes inactive, wait this long before closing; an `Active` of any source of that key before the deadline cancels it (flap merge). **0 means no merging at all** (S7) |
| `max_open` | 600 s | 30 s to 3,600 s | an event open this long on the monotonic clock is closed (rule 4) |
| tick | 250 ms | constant | the service sends a `Tick`; a deadline with no other input fires at most one tick late |
| open bucket | burst 10, one token per 10 s | constants | **per (camera, kind)**, so 360 opens per hour sustained; rule 7 |

Why 5 s: ADR 0002 section 2 measured Baichuan `MD` to `none` at 2 to 12 s with one push per transition, so activity that
pauses for a moment produces a short `none` gap; Tapo toggles `IsMotion` on its own cadence (277 `Motion` lines in three
short watches). Five seconds merges the common stutter without making the end of an event feel late; it is a default, not a
measured optimum (open risk 3).

State is per key `(camera, kind)`: `active` (sources currently `Active` and not latched), `latched` (sources, rule 5), the
open event if any (id, `seen` = the stored `sources` union, `started` wall and mono, an optional hold deadline with the wall
time of the stop that started it), an optional **pending open** (rule 7) and the bucket. Keys number at most `cameras x 8`,
so the state is bounded by the registry, not by the device.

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
   continuous activity longer than `max_open` is reported as its first `max_open` (open risk 4).
6. **`Lost` from source s on camera c.** For every key of c: clear s from `latched`. If an event of that key is **in its
   hold**, do nothing (the hold completes as `stopped` at the stop's wall time, S4c). Otherwise remove s from `active`, and
   if `active` is now empty and an event is open, close it **at once** as `source_lost` with `ended_at` = the wall time of
   the `Lost` input (S4). A key with another source still active keeps its event (S4b). `Connected` needs no engine step;
   the drivers' own change-detection state is reset at both `Lost` and `Connected` (section 7).
7. **Open rate limit, per `(camera, kind)`.** Opening an event takes a token (burst 10, one token per 10 s of monotonic time,
   refilled lazily from `m`). A kind's bucket is independent of the other kinds', so a busy `motion` cannot starve `person`
   (S10). With no token the `Active` is **not dropped**: the source enters `active` and a single **pending open** is
   recorded for the key with the original `Active` arrival (`started_at`) and, if the source goes inactive first, the stop's
   wall time. When a token is available (checked by the expiry pass) the event is opened with that original `started_at`
   and, if a stop was recorded, closed at once as `stopped` at the stop's wall time (S10, S13). Pending opens are counted
   (`events_pending_opens`) and limited to one per key. Only a **new** event costs a token; joining an open or holding one
   does not. This bounds what a hostile camera can put into the database to 360 events/hour per (camera, kind), on top of
   the per-camera row cap (section 8).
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
| S9 saturation | A active at mono `u64::MAX - 5`; inactive at `MAX - 4`; tick at `MAX` | closes `stopped`, no panic or wrap |
| S10 per-kind bucket | hold 0; 11 `motion` open/close pairs 100 ms apart; `person` active 1,500 | 10 `motion` events open at once; the 11th `Active` is **deferred, not dropped**; `person` opens immediately (own bucket) |
| S13 deferred open | S10 up to mono 9,999, then a tick at 10,000 | 10 motion opens at 9,999; at 10,000 the 11th is `Opened` with its **original** `started_at` (`T0+1,000`) and, its stop having been recorded, `Closed` `stopped` at `T0+1,050` |
| S12 reconnect | A active 0; A inactive 1,000; `Lost` A 1,500; `Connected`; A active 2,000; A inactive 3,000 | one event, same id, no second `Opened`, no token taken; `Closed` at `T0+3,000` |
| S14 shutdown | A active 0; `Shutdown` at 500 | `Closed` `restart` `ended_at = T0+500` |
| P phase table | S1, S1b, S2, S3, S3b, S3c, S4, S4b, S4c, S5, S5b, S6, S7, S10/S13, S12 | **identical normalised output with no ticks and with a tick every 1, 7, 250 and 997 ms** (S8, S8b depend on input order by definition and are excluded) |
| W1 stalling store | `apply` never returns | WebSocket frame for an `Active` arrives < 500 ms; the intake queue stays empty; `Tick` fires on time |
| W2 failing store | `apply` returns an error | same; every `Closed` is retried with backoff until the store recovers, then all rows converge |
| W3 queue coalescing | writer stalled; one id gets `Opened`, 100 `Updated`, `Closed` | one queued entry (the `Closed`), FIFO position of the first; overflow counter 0 |
| W4 queue overflow | writer stalled; 5,000 distinct ids `Opened` | `Opened`/`Updated` of ids beyond the 4,096 soft limit are dropped and counted; their later `Closed` is accepted and upserts the row |
| W5 backward step in store | event `started_at` T0+50,000; touch at wall T0+10,000 | `updated_at = T0+50,000` (SQL `MAX`); no CHECK failure; row can still be closed |
| W6 monotonic upsert | row closed; then a stale `Updated`, then a second `Closed` with a later time, then `Closed` over an `abandoned` row | the row keeps its first close; each stale write is a no-op (`WHERE ended_at_ms IS NULL`) |
| W7 orphan sweep | row open in the DB, absent from the engine and from the queue, `updated_at` older than 90 s | closed as `abandoned` at `min(updated_at, started+3.6M)`; a row whose `Closed` is still queued is **not** swept |
| W8 flooding camera | camera X writes 500 closed rows, camera Y 5, cap 100 | X keeps its newest 100, Y keeps 5 |

Further tests the implementing ticket must add (TEST-6/8/9): two sources stopping at the same mono; a property test (TEST-9)
that for any signal and tick sequence there is at most one open event per key, `ended >= started`, `seq` strictly increases,
`sources` never shrinks, the normalised output is independent of the tick schedule, and every `Opened` gets exactly one
`Closed` once inputs stop and a tick passes `max_open`; and a mutation check of each guard (the appendix lists the mutants
the prototype's scenarios kill).

### 5. Crash and restart

The row exists from `Opened` (option 4 rejected). The writer (section 6) refreshes `updated_at` of the open events every
**30 s** (`touch`, at most `cameras x 8` ids; it publishes nothing). At start-up, **before** any driver starts,
`recover_open(now)` closes every row with `ended_at_ms IS NULL` as `ended_at = min(updated_at, started_at + 3,600,000)`,
reason `restart`, so a crash costs at most 30 s of end-time accuracy and no event stays "open" forever. A graceful stop feeds
`Shutdown` (rule 8) and drains the writer queue before exit (bounded by `limits.grace`). Ids are allocated by the engine
from a counter seeded at start-up from `sqlite_sequence` (`AUTOINCREMENT` keeps the high-water mark after rows are pruned),
so ids are not reused across restarts **for events that were stored**. An `Opened` that never reached the store (overflow or
a crash before the write) may have its id reused after a restart; a client that saw it holds a stale `epoch` (section 9) and
discards its state on reconnect, so the reuse is not observable. `EventId` is `u64` in core and `i64` in SQLite; the index
converts with a checked conversion (ids stay below 2^63) and refuses a row outside it.

An event in progress at a restart shows as two events (the `restart` one and a new one at the next `Active`); a camera that
does not repeat its state after a reconnect (Dahua has no initial state, ADR 0002 section 3) loses the remainder of that
activity (open risk 5).

### 6. The service (`wardenlens-events`)

Two tasks, a bounded intake queue and a write queue; **the engine task never awaits the store.**

```
drivers --mpsc 1024--> engine task --(same std lock, no await)--> broadcast 1024  --> WebSocket tasks
                           |                                       open-set + seq
                           +--submit (sync, non-blocking)--> write queue --> writer task --> EventStore port
```

**Engine task.** One task owns the `Engine`. It reads the intake `mpsc` (capacity **1024**, fed by one task per
`(camera, channel)` source; drivers `send().await`, so a full queue pauses that driver, never the video path) and a 250 ms
interval (`MissedTickBehavior::Delay`). For each transition it does, in this order and **with no `.await` between**:
update the shared open-set and `seq` and `broadcast::send` under one `std::sync::Mutex` (held for a few microseconds, never
across an await; this is the lock `subscribe` takes, so a snapshot is consistent), then `WriteQueue::submit(transition)`,
a synchronous, non-blocking call. The engine does O(1) work per input, so the intake queue does not fill.

**Write queue.** An in-memory map keyed by `EventId` that keeps the latest transition per id plus a FIFO of ids:
- **Coalescing and order.** A new transition for an id already queued replaces the queued one in place (the transition
  carries the whole event), so there is one entry per id and writes stay FIFO per id. An id is written in the order of its
  first appearance.
- **Capacity.** A soft limit of **4,096** entries. When it is reached, an `Opened` or `Updated` for a **new** id is dropped
  and counted (`events_write_overflow`); the event's later `Closed` carries the whole event and is an upsert, so the row
  appears at close. A `Closed` is **always accepted**, even above the soft limit, up to a hard ceiling of **65,536** entries
  (about 20 MB); past that the oldest `Closed` is dropped, counted (`events_lost_closed`) and raised as a health error. The
  ceiling is not reachable unless the store has been unavailable for hours at the worst-case open rate; it exists because
  memory must be bounded (SEC-2), and the orphan sweep below repairs the row.

**Writer task.** The only caller of `EventStore` (`apply`, `touch`, `sweep_orphans`, `prune`, `recover_open`). It pops the
oldest entry and calls `apply`; on error it retries the **same entry** with backoff 100 ms, doubling to 30 s, forever for a
`Closed` and **three times** for an `Opened` or `Updated` (then dropped and counted, the `Closed` will upsert). It refuses a
transition whose `seq` is not greater than the last `seq` it applied for that id (kept in memory while the id is queued or
open). It also runs `touch` every 30 s, the orphan sweep every 60 s and the prune every 300 s (section 8), each as its own
call so none blocks `apply` for long.

**Idempotent, monotonic upsert.** `apply` is `INSERT ... ON CONFLICT(id) DO UPDATE ... WHERE events.ended_at_ms IS NULL`
(section 8): it ORs `sources`, takes `MAX` of `updated_at_ms`, and **never overwrites a non-NULL `ended_at_ms`**. A stale or
repeated write (a retry that succeeded twice, an old `Updated` after a `Closed`, a second `Closed`) is therefore a no-op
(W6), and a retry after a transient fault is safe.

**Orphan sweep.** Every 60 s the writer reads the rows with `ended_at_ms IS NULL AND updated_at_ms < now - 90 s`, drops the
ids that are open in the engine (read from the shared open-set) or still in the write queue, and closes the rest as
`abandoned` (`ended_at = min(updated_at, started_at + 3,600,000)`). This is what repairs a row whose `Opened` was written
but whose `Closed` was lost (W7, W4). The queue check matters: a closed event whose `Closed` is merely waiting must not be
swept (W7).

**Ports and the index.** The index crate has **synchronous** methods (it has no tokio dependency, and its `Index` is one
`Mutex` shared with the recorders and the storage task). The async ports of section 2 are implemented in
`wardenlens-cli::wiring` by `SharedIndex`, which wraps each call in `spawn_blocking`. The consequences, stated here because
the writer is a new client of that lock: each `apply` is one short transaction, and **each prune statement takes its own lock
acquisition** (at most 1,000 rows per statement), so a recorder's `insert` never waits behind more than one of them. Lock
contention with the recorder is open risk 6.

Because the broadcast precedes the write, a client that receives `opened` and immediately asks `GET /api/v1/events/{id}` may
get a 404 for a few milliseconds, or longer while the store is down. This is documented, not hidden: the WebSocket event
and its snapshot are the authority for live state.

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
only when it changes, so the engine sees transitions. **Every driver resets that change-detection state at `Lost` and at
`Connected`**, so the first message after a reconnect re-emits the current level (a Baichuan `MD` that is still on after a
reconnect becomes an `Active` again; without the reset it would be suppressed as "unchanged" and the activity lost). The ONVIF adapter must not sleep between `PullMessages` calls (R7,
section 10) and renews the subscription without emitting `Lost` (the camera's `Initialized` messages re-establish state).
Camera-supplied strings are never copied into an event; the kind is a closed enum, so a camera cannot inject text into the
feed or the database (SEC-2).

### 8. Storage: schema, retention, queries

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
```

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
of the `max_open` range, which is why `max_open_secs` may not exceed 3,600. Size: about 60 bytes of data and three index
entries, roughly 200 bytes a row.

**Retention** (`EventStore::prune`, run by the writer every 300 s; each statement deletes at most 1,000 rows and takes its own
lock acquisition; at most 10 statements per run and camera). An open event is never pruned. A **closed** event is deleted when:

1. **Recording rule (the ticket's rule).** Its camera has at least one segment and `ended_at_ms` is before the `started_at_ms`
   of the camera's **oldest remaining segment** (`SELECT MIN(started_at_ms) FROM segments WHERE camera_id = ?`, the first
   entry of `segments_camera_start`). An event whose video is gone from every tier is history without a picture. A camera
   without segments does not match (`NULL`): a new camera or a stopped recorder does not wipe its events.
2. **Age rule (an addition to the ticket; deviation).** `ended_at_ms < newest_segment_end - events.max_age`, where
   `newest_segment_end = SELECT MAX(ended_at_ms) FROM segments WHERE camera_id = ?`. It is **data-relative**: it never reads
   the wall clock for the cutoff, so a clock that jumps cannot make everything old at once. It is **suspended** while the
   clock is not plausible (outside 2000 to 2099, ADR 0005 section 2) and while `newest_segment_end > now + 24 h` (data from
   the future: the clock stepped back). A camera with no segments is not aged out by this rule (it is bounded by rule 3).
   Residual: a forward step that stays forward is indistinguishable from real elapsed time, and the recordings made after
   it do advance `newest_segment_end`; the operator's remedy is a larger `max_age`. Default 30 days (1 to 365 days).
3. **Per-camera row cap (replaces the ticket's global row cap).** If a camera has more than `events.max_rows_per_camera` closed
   rows (default **20,000**, 100 to 200,000), the oldest by `(started_at_ms, id)` **of that camera** are deleted. A global cap
   let one flooding camera push every other camera's history out; per camera, the flood stays in its own budget (W8). At the
   bucket rate (360 per hour per kind, 8 kinds) a flooding camera fills its 20,000 rows in under 7 hours, and nobody
   else loses a row. The camera list for the pass is `SELECT DISTINCT camera_id FROM events` (a covering index scan).

Prune is **not** run by the storage tick (second deviation): the storage task is a blocking thread that owns the segment
index and `tier` writes and is generic over file and usage ports (`StorageLoop<I, F, U>`), and an event outliving an eviction
by up to five minutes costs nothing. The recording rule still reads exactly what the storage tick changes (the segment
rows). A pinned-clip feature will add a `pinned` column in a later migration and exclude pinned rows from rules 1 to 3.

**List query** (`EventLister::list`, for `GET /api/v1/events`): keyset order `started_at_ms DESC, id DESC`. An event can
start before `from` and still overlap, but never by more than its maximum duration, so the query adds the lower bound
`started_at_ms >= from - 3,600,000` and the plan stays `SEARCH events USING INDEX events_camera_start (camera_id=? AND
started_at_ms>? AND started_at_ms<?)` instead of scanning the camera's history. The cursor is opaque, at most 256 bytes and
bound to the filter that issued it (as ADR 0005's segment cursor is bound to a camera); a malformed or foreign cursor is a
client error, not a 500.

### 9. The event WebSocket

**Scope.** This section is the **event socket only**: route `GET /api/v1/events/ws`, key `api.event_ws_max_connections`.
**Every limit below applies to the event socket alone.** Live video (owner ruling: fMP4 over WebSocket for internet clients)
gets its own route, framing, limits and ADR (0008); nothing here (4 KiB messages, close on a binary frame, the connection
cap) constrains it. What the two sockets share is **plumbing only**: the `ws` dependency, `serve_connection_with_upgrades`,
the permit hand-off and the self-observed shutdown described under "Plumbing".

**Auth.** HTTP/1.1 upgrade only (the server is http1 only, ADR 0004 section 9). Authentication happens **before** the
upgrade through the same principal extractor as the REST routes (today `Authorization: Bearer wl_...`; later sessions, per
the owner ruling and the UI ADR). Whatever credential is used:

- Credentials are **never** accepted in the URL or in `Sec-WebSocket-Protocol` (logs, history, proxies). A browser cannot set
  `Authorization` on a WebSocket, so the browser UI relies on the session cookie mechanism; scripts use the header.
- A cookie-authenticated upgrade **must** carry an `Origin` equal to the request's own origin or an allow-listed one (the UI
  ADR owns that key); a missing or foreign `Origin` is `403` (cross-site WebSocket hijacking). Header-token requests need no
  `Origin` check. Until the session mechanism exists only header-token clients can use the route (safe default).
- The principal is **re-validated every 30 s**; a failure closes the socket with **4401**. `admin` and `viewer` may both read.

**Limits (event socket only).**

| limit | value |
|---|---|
| open event sockets | `api.event_ws_max_connections`, default 16, 1 to 256; the 17th upgrade gets `503` |
| per principal | 4 sockets per principal (token id or user id); the 5th gets `429`. Bounds what one stolen or looping credential can hold |
| inbound | **one number: 125 bytes**, set as both `max_message_size` and `max_frame_size` (125 is the RFC 6455 ceiling for a control frame, so pings and pongs fit and nothing else matters). A larger frame closes with **1009**. Any text or binary data frame, whatever its size, closes with **1008**: the client sends nothing in v1 |
| outbound message | at most 4 KiB, an **application check** before the send (an event message is about 250 bytes; a larger snapshot is split); not a tungstenite setting |
| write buffer | `write_buffer_size` 4 KiB and `max_write_buffer_size` 16 KiB, so a stalled peer cannot grow a buffer; each message is sent with `send().await` **one at a time** (never `feed` batches) under a 5 s timeout |
| ping / pong | server `Ping` every 20 s; no `Pong` within 10 s closes the socket |
| slow client | a send that does not complete in 5 s closes with **1013** |
| lifetime | none beyond the re-validation; **1001** on server shutdown |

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

**Messages.** JSON text frames, UTF-8, one object per frame, each with `"v": 1` and a `"type"`. Clients ignore unknown
`type` values and unknown fields.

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

**Connect sequence.** `hello`, then `snapshot` (all currently open events, at most `cameras x 8`, split into several
`snapshot` messages with `"more":true` on all but the last if one would exceed 4 KiB), then `event` messages. A snapshot's
`seq` is the `seq` of the **last transition already reflected in the open set** (0 if none since boot), so the client
applies only `event` messages with a larger `seq`. A changed `epoch` on reconnect means `seq` restarted: the client discards
its state and uses the snapshot, and reads `GET /api/v1/events?from=` for history it missed. Closed events are **not**
replayed over the socket; history is the REST list's job.

**Lag.** The feed is a `tokio::sync::broadcast` of capacity **1024** transitions. One engine step can emit up to
`cameras x 8` transitions (a `Shutdown`, or a tick that expires many keys), 512 for 64 cameras, so one burst always fits and
a subscriber is lagged only by being slow, not by a single step. A slow subscriber gets `RecvError::Lagged(n)` (M1: capacity
4 and 10 sends gave `Lagged(6)` and then the oldest retained message). The socket task sends **`resync`, which means
"replace your whole open set with the snapshot that follows; drop any event you hold as open that the snapshot omits"**, then a
fresh `snapshot` taken together with a new subscription (one `std` lock, no `.await` held across it, section 6), and
continues. It never closes for lag, never buffers on the subscriber's behalf, and the engine is never slowed by a subscriber
(`send` does not block; with no subscriber it returns an error the service ignores, M1).

### 10. R7 (event visible within 2 s)

R7 starts when the event **happens in the camera**, and Wardenlens can only observe from its **arrival**. What this design
controls: no start debounce (an `Active` opens and broadcasts in the same engine step), a token bucket that defers instead
of dropping (so an open is never lost, but a burst beyond 10 opens per kind can be late by up to 10 s per token, which R7 does
not cover and rule 7 bounds), no sleep between `PullMessages` calls (a message that arrives between two calls waits for the
next call, a round trip of 6 to 9 ms, ADR 0002 section 4), push channels read continuously, and **a store that cannot stall
the feed**: the engine never awaits it (section 6). The in-process cost measured here is the broadcast wake (p99 154 ns
on this host, M1); the engine step is a hash lookup and a few integer operations.

Budget (design values, not measurements except where marked): driver read to `Arrival` stamp 0 ms; engine step plus
broadcast under 1 ms; WebSocket write to a LAN client under 50 ms; **in-process arrival-to-client target 500 ms**, leaving 1.5 s
for the camera and the network. **Not measured and not controllable here:** the camera's own delay between detection and
notification (no spike recorded detection-to-notify latency). The acceptance test therefore has two parts: a CI test with fake
sources that asserts arrival-to-WebSocket-frame under 500 ms **with a stalling store and with a failing store** (W1, W2) and
with a full 1,024-item intake queue; and a live check by the adapter tickets that logs notify-minus-detect against a walk in
front of a real camera. A camera that exceeds 1.5 s on its own fails R7 for a reason this ADR cannot fix (open risk 1).

### 11. Config keys (`[events]`, whole seconds like the rest of the file)

| key | default | bounds |
|---|---|---|
| `events.hold_secs` | 5 | 0 to 60 |
| `events.max_open_secs` | 600 | 30 to 3,600 |
| `events.max_age_secs` | 2,592,000 (30 days) | 86,400 to 31,536,000 |
| `events.max_rows_per_camera` | 20,000 | 100 to 200,000 |
| `api.event_ws_max_connections` | 16 | 1 to 256 |

Unknown keys are refused, as everywhere. The defaults are generic and the engine takes them as a value (ARCH-7); nothing
depends on the camera count or models. The constants in sections 4, 6 and 9 (tick, bucket, queue sizes, per-principal cap,
timeouts) are not configurable in v1.

### 12. REST (`wardenlens-api`; details belong to the API ticket)

`GET /api/v1/events` follows `/recordings` (`wardenlens-api/src/recordings.rs`): `camera` (optional), `kind` (optional, one
value), `from`/`to` (RFC 3339, `from > to` is 400; selects events overlapping `[from, to)`; an open event overlaps everything
after its start), `limit` (default 100, 0 or more than 1,000 is 400, never clamped), `cursor` (opaque, 256 bytes at most),
response `{ "events": [...], "next_cursor": ... }`. `GET /api/v1/events/{id}`: 404 if unknown. Read-only; no mutating event
route in this epic. The routes are in the committed OpenAPI snapshot (`docs/openapi.json`, #280); the WebSocket message
schemas are documented in the API ticket's rustdoc and a JSON-schema test, because OpenAPI 3.1 does not describe WebSocket
frames. The WebSocket upgrade route is **not** part of any other socket's contract.

## Measurements

All on this host, synthetic data only, in directories made with `mktemp -d` under the session scratchpad and **removed
afterwards**; nothing contacted a camera, the NVR, docker or port 8080; no package was installed (cargo ran `--offline` on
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

**M2. Engine rules.** Appendix B, a std-only prototype of section 4 rules 1 to 8 (no I/O, about 220 lines),
`rustc --edition 2021 -O engine.rs && ./engine`. It asserts scenarios S1 to S14, **and runs every phase-independent scenario
under five tick schedules** (no ticks, then a tick every 1, 7, 250 and 997 ms) comparing the normalised output. Output:

```
S1 flap merges: phase independent (periods none/1/7/250/997)
... (the same line for S1b, S2, S3, S3b, S4, S4b, S4c, S5, S5b, S6, S7, S12, S10/S13, S3c)
S3c: a latched source's repeated Active does not reopen: ok
S10/S13: 10 opened at once, 11th deferred until a token returned at 10,000 ms, original start kept, person unaffected
S8 late input is treated as arriving at the last mono: ok
S8b late Inactive holds from the last mono: ok
S9 mono near u64::MAX saturates, closes, does not panic: ok
S14 shutdown closes as restart: ok
```

Mutation check (TEST-8), each mutant applied to the prototype and run; every one failed an assertion: dropping the
expire-before-apply pass (fails the phase table on S3b); letting a hold ignore the `max_open` deadline (fails S3b); no
clamp of a stale mono (fails S8b); dropping the latch (fails S3c); letting `Lost` act during a hold (fails S4c); never
opening a deferred event (fails S10/S13); always opening without a token (fails S10/S13). The prototype is **not** the
implementation and does not exercise the writer queue, `touch`, the sweep or the store (W1 to W8 are for the implementing
ticket's tests); it shows the rules are consistent, terminating and independent of tick phase on these sequences. Scenarios
S3b, S4c, S7, S8b, S10 and the phase table were added after the first review; the first draft's rules failed them.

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
rule 1 removed 1 ; rule 2 removed 1 ; rule 2 with a wall clock 3 days behind the data removed 0 (suspended)
left [('cam-a', 1, 0), ('cam-a', 1, 1), ('cam-b', 1, 0)]   (an open event and a camera without segments survive)
overlap list plan: SEARCH events USING INDEX events_camera_start (camera_id=? AND started_at_ms>? AND started_at_ms<?)
sweep plan: SCAN events USING INDEX events_open
```

Rule 2 removed the event between the two segments that ended more than 30 days before the newest segment, and kept the one
within 30 days. The prune statements are bounded by `LIMIT` in production (section 8); the probe's rule statements omit it
for brevity. The real index crate uses `rusqlite` (ADR 0005 section 4), possibly a different SQLite build; the implementing
ticket re-runs the plan check there. Not measured: prune at 1,000,000 rows (open risk 7).

**M4. Facts read from the tree** (no command output worth quoting): `Cargo.lock` has `sha1 0.11.0` only; `tungstenite`,
`tokio-tungstenite`, `utf-8` and `data-encoding` are absent from the lock and from `~/.cargo/registry/src`; the
`axum-0.8.9` `ws` feature and its `sha1 = "0.10"` requirement; `hyper-util 0.1.21` has `serve_connection_with_upgrades`;
`wardenlens-cli::wiring::http` uses `serve_connection` and `GracefulShutdown::watch`; `migrate.rs` lists migrations 1 to 4;
`wardenlens-index` has no tokio dependency and the cli wraps one shared `Index` (`SharedIndex`); `catalogue::EventKind` is
`#[non_exhaustive]` and has no `ALL`.

## Downstream tickets

Epic #17 is not planned yet; this table is the input for `/plan-epic #17`. Where a ticket and this ADR disagree, this ADR
wins (ADR 0004 convention). Each row's tests include the TEST-9/P6 items named above.

| task (new ticket) | what this ADR fixes for it |
|---|---|
| core `events` module | types, `EndReason`, `Engine` with `EnginePolicy`, the section 4 rules and the S/P scenario table as tests, the property test, the ports of section 2; catalogue `EventKind::Animal`, `EventKind::ALL`, `event_code()`/`from_event_code()` as an exhaustive `match` **in core** (the defining crate is not bound by `non_exhaustive`; `ClientDisconnect` has no code) and a table test over `ALL` that code, `as_str` and the CHECK range agree (TEST-9); `[events]` config keys with bounds (section 11) |
| index: `events` migration and **synchronous** methods | the DDL, CHECKs and upsert of section 8, kind/source/reason code mapping through core's `event_code()`, sync `apply`/`touch`/`recover_open`/`sweep_orphans`/`prune`/`list`/`get`/`next_id` (from `sqlite_sequence`), the three prune rules with one lock acquisition per statement, plan re-check on `rusqlite`; a read-only open of an older index reports `NeedsMigration` as for migration 4. No tokio in the index crate |
| cli `SharedIndex` event ports | the async `EventStore` and `EventLister` implementations: `spawn_blocking` around the shared `Mutex<Index>` (section 6) |
| events service crate | the two tasks and the write queue of section 6 (capacities 1024 / 4,096 / 65,536, coalescing, retry policy, monotonic upsert use, sweep, touch, prune cadence), `recover_open` at start-up, counters and the `latched` health report, `EventFeed`/`EventSubscribe` with a consistent snapshot under one `std` lock; tests W1 to W8 |
| ONVIF PullPoint source | `SignalSource` for ONVIF per ADR 0002 section 4 (PT5S, host-only pull-point address check) and the section 7 mapping; no sleep between polls; change-detection reset at `Lost` and `Connected` |
| Baichuan source (`wardenlens-baichuan`) | login plus MSG 31/33 per ADR 0002 section 2, written independently (no neolink code), the section 7 mapping with change detection **reset on reconnect** (the first push after `Connected` re-emits the current level); person/vehicle/animal marked unobserved until #78 |
| Dahua source (`wardenlens-dahua`) | CGI attach long-poll, digest auth, TCP keepalive and read-idle timeout (heartbeat not honoured), the section 7 mapping |
| API: `/events` and `/events/ws` | sections 9 and 12; axum `ws` (after owner approval); `serve_connection_with_upgrades`; explicit permit hand-off; self-observed shutdown; the limits table; tests: 16 sockets plus one stuck across graceful shutdown, lag to `resync`, revalidation close 4401, no credentials in the URL, `Origin` check once sessions exist, per-principal cap, an inbound frame over 125 bytes (1009), a data frame (1008), `max_write_buffer_size` with a peer that never reads |
| cli wiring | sources per camera from the registry (ARCH-7), start the service, `api.event_ws_max_connections`, config validation |
| R7 verification | the two-part acceptance test of section 10, with a stalling and a failing store |

## Consequences

- Easier: one tested state machine for every channel and for the Phase 3 GPU signals; deterministic tests (time is an input
  and no rule depends on tick phase); thin adapters that cannot disagree about timing; live events and a consistent snapshot
  from one socket; the feed cannot be stalled by the database; storage and the feed are bounded by the registry (keys) and
  by constants, not by the device; one camera cannot evict another's history.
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
  - A burst of more than 10 opens of one kind per camera is delayed (never dropped) at 6 per minute.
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
6. **Lock contention on the shared `Mutex<Index>`.** The writer adds one short transaction per transition, a touch per 30 s, a
   sweep per 60 s and prune statements per 300 s to a lock the recorders and the storage task already use. Each statement is
   bounded, but a recorder `insert` can still wait behind one; the implementing ticket measures recorder insert latency with
   the writer running and, if needed, moves events to a second connection (a separate SQLite handle on the same file).
7. **Prune cost at the ceiling** is not measured at 1,000,000 rows (the per-camera cap and the run bound keep it small in
   practice).
8. **The WebSocket dependency chain and its licence/advisory status are unmeasured** (M4, Owner actions).
9. **Event ids are only meaningful within a database and a boot**: restoring an old index backup reuses ids, and an unstored
   `Opened` may reuse an id after a restart. Clients must key on `epoch` and refetch on reconnect (section 9).
10. **Forward clock step that stays forward** makes older events eligible under the data-relative age rule (section 8 rule 2);
    the guards cover implausible and backward clocks only.
11. **Hard ceiling of the write queue** (65,536 entries): reachable only after hours of a dead store; a `Closed` is then lost
    and the sweep closes the row as `abandoned`. Counted and raised as a health error.

## Owner actions

None are needed to merge this ADR. Before the **API `/events/ws` ticket** can build, the owner must approve one new dependency
decision, because nothing was installed or downloaded here:

1. **Approve axum's `ws` feature** (adds `tokio-tungstenite` 0.29 and `tungstenite`, plus `sha1` 0.10 beside the workspace's
   0.11, and likely `utf-8`, `data-encoding`/`base64` pieces). The implementing agent runs `cargo fetch` and `cargo deny check`
   (they need the crates.io index, so they cannot run in this offline spike), records the unique-crate delta and licences in
   its PR as ADR 0004 section 10 did for the others, and stops if a licence is not on the `deny.toml` allow list. The
   alternative, a hand-written RFC 6455 codec over hyper's upgrade, is rejected as a security-sensitive parser nobody needs
   to own (masking, fragmentation, length limits). The same approval serves the live-video socket of ADR 0008.
2. **No tool is needed for the gate**: this ADR adds no wasm, no `wasm-bindgen-cli` and no Chrome dependency.

## Appendix: prototype and probe sources (synthetic data only; re-runnable)

Re-run in a scratch directory made with `mktemp -d`, then delete it. **A** needs the existing cargo registry cache
(`cargo run --offline --release`); **B** is `rustc --edition 2021 -O engine.rs && ./engine`; **C** is `python3 -I schema.py`.
The `P` phase-table check lives inside B. To mutation-check, change one guard at a time (the list in M2) and see an assertion fail.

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
// Throwaway prototype of the ADR 0007 engine rules (round 2). std only, synthetic data. Not production code.
use std::collections::BTreeMap;
const T0: i64 = 1_700_000_000_000; // a valid UnixMs
const MAXCAP: i64 = 3_600_000;
const BURST: u64 = 10;
const REFILL_MS: u64 = 10_000;
#[derive(Clone, Copy, PartialEq, Debug)] enum St { Active, Inactive }
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)] enum Reason { Stopped = 1, MaxDuration = 2, SourceLost = 3, Restart = 4 }
#[derive(Clone, Copy, PartialEq, Debug)] enum Inp { Sig(char, u8, u8, St), Lost(char, u8), Tick, Shutdown }
// Normalised record: no ids, so runs with different tick phases compare equal.
#[derive(Clone, PartialEq, Debug, PartialOrd)]
struct Rec { cam: char, kind: u8, change: &'static str, srcs: u8, start: i64, end: Option<i64>, reason: Option<Reason> }
struct Open { seen: u8, sw: i64, sm: u64, hold: Option<(u64, i64)> }
struct Pend { sw: i64, srcs: u8, stop: Option<i64> }
struct Key { active: u8, latched: u8, ev: Option<Open>, pend: Option<Pend>, tokens: u64, refill_at: u64 }
struct Eng { keys: BTreeMap<(char, u8), Key>, hold: u64, max: u64, last: u64 }
impl Key {
    fn new() -> Self { Key { active: 0, latched: 0, ev: None, pend: None, tokens: BURST, refill_at: 0 } }
    fn refill(&mut self, m: u64) {
        let n = m.saturating_sub(self.refill_at) / REFILL_MS;
        if self.tokens + n >= BURST { self.tokens = BURST; self.refill_at = m; }
        else { self.tokens += n; self.refill_at = self.refill_at.saturating_add(n * REFILL_MS); }
    }
    fn take(&mut self, m: u64) -> bool { self.refill(m); if self.tokens > 0 { self.tokens -= 1; true } else { false } }
}
fn clamp(end: i64, start: i64) -> i64 { end.max(start).min(start + MAXCAP) }
impl Eng {
    fn new(hold: u64, max: u64) -> Self { Eng { keys: BTreeMap::new(), hold, max, last: 0 } }
    fn open(k: &mut Key, id: (char, u8), srcs: u8, sw: i64, sm: u64, out: &mut Vec<Rec>) {
        k.ev = Some(Open { seen: srcs, sw, sm, hold: None });
        out.push(Rec { cam: id.0, kind: id.1, change: "opened", srcs, start: sw, end: None, reason: None });
    }
    fn close(k: &mut Key, id: (char, u8), end: i64, r: Reason, out: &mut Vec<Rec>) {
        if let Some(e) = k.ev.take() {
            out.push(Rec { cam: id.0, kind: id.1, change: "closed", srcs: e.seen, start: e.sw, end: Some(clamp(end, e.sw)), reason: Some(r) });
        }
    }
    fn expire(&mut self, m: u64, out: &mut Vec<Rec>) {
        let max = self.max;
        for (id, k) in self.keys.iter_mut() {
            if let Some(e) = &k.ev {
                let max_due = m >= e.sm.saturating_add(max);
                match e.hold {
                    Some((dl, stop)) if m >= dl || max_due => Self::close(k, *id, stop, Reason::Stopped, out), // no latch
                    None if max_due => {
                        let end = e.sw + max as i64;
                        k.latched |= k.active; k.active = 0; // per-source latch, only for sources still active
                        Self::close(k, *id, end, Reason::MaxDuration, out);
                    }
                    _ => {}
                }
            }
            if k.ev.is_none() && k.pend.is_some() && k.take(m) {
                let p = k.pend.take().unwrap();
                Self::open(k, *id, p.srcs, p.sw, m, out);
                if let Some(stop) = p.stop { Self::close(k, *id, stop, Reason::Stopped, out); }
            }
        }
    }
    fn step(&mut self, inp: Inp, wall: i64, mono: u64, out: &mut Vec<Rec>) {
        let m = mono.max(self.last); // an earlier mono counts as arriving at the last one
        self.last = m;
        self.expire(m, out);
        let hold = self.hold;
        match inp {
            Inp::Sig(c, kind, src, st) => {
                let bit = 1u8 << src;
                let id = (c, kind);
                let k = self.keys.entry(id).or_insert_with(Key::new);
                match st {
                    St::Active => {
                        if k.latched & bit != 0 { return; }
                        k.active |= bit;
                        if let Some(e) = &mut k.ev {
                            e.hold = None;
                            if e.seen & bit == 0 { e.seen |= bit; out.push(Rec { cam: c, kind, change: "updated", srcs: e.seen, start: e.sw, end: None, reason: None }); }
                        } else if let Some(p) = &mut k.pend { p.srcs |= bit; p.stop = None; }
                        else if k.take(m) { Self::open(k, id, bit, wall, m, out); }
                        else { k.pend = Some(Pend { sw: wall, srcs: bit, stop: None }); }
                    }
                    St::Inactive => {
                        if k.latched & bit != 0 { k.latched &= !bit; return; }
                        k.active &= !bit;
                        if k.active == 0 {
                            if let Some(e) = &mut k.ev { if e.hold.is_none() { e.hold = Some((m.saturating_add(hold), wall)); } }
                            else if let Some(p) = &mut k.pend { p.stop = Some(wall); }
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
                        else if let Some(p) = &mut k.pend { p.stop = Some(wall); }
                    }
                }
            }
            Inp::Tick => {}
            Inp::Shutdown => {
                for (id, k) in self.keys.iter_mut() { Self::close(k, *id, wall, Reason::Restart, out); k.pend = None; k.active = 0; }
            }
        }
        self.expire(m, out); // hold = 0 and deferred opens
    }
}
// A scenario: (mono, wall offset from T0 or None for = mono, input). `period` inserts Ticks.
type Ev = (u64, Option<i64>, Inp);
fn run(hold: u64, max: u64, evs: &[Ev], period: Option<u64>, end: u64) -> Vec<Rec> {
    let mut e = Eng::new(hold, max); let mut out = Vec::new();
    let mut next = period;
    let mut i = 0;
    loop {
        let ev_t = evs.get(i).map(|x| x.0);
        match (ev_t, next) {
            (Some(t), Some(n)) if n < t => { e.step(Inp::Tick, T0 + n as i64, n, &mut out); next = Some(n + period.unwrap()); }
            (Some(t), _) => { let (m, w, inp) = evs[i]; e.step(inp, T0 + w.unwrap_or(m as i64), m, &mut out); let _ = t; i += 1; }
            (None, Some(n)) if n <= end => { e.step(Inp::Tick, T0 + n as i64, n, &mut out); next = Some(n + period.unwrap()); }
            _ => break,
        }
    }
    e.step(Inp::Tick, T0 + end as i64, end, &mut out);
    out
}
fn norm(mut v: Vec<Rec>) -> Vec<Rec> { v.sort_by(|a, b| a.partial_cmp(b).unwrap()); v }
fn closed(v: &[Rec]) -> Vec<(i64, Reason)> { v.iter().filter(|r| r.change == "closed").map(|r| (r.end.unwrap() - T0, r.reason.unwrap())).collect() }
fn opened(v: &[Rec]) -> usize { v.iter().filter(|r| r.change == "opened").count() }
use Inp::*; use St::*;
fn main() {
    let c = 'a';
    let (a, b) = (0u8, 1u8);
    let mut all: Vec<(&str, u64, u64, Vec<Ev>, u64, bool)> = Vec::new(); // name, hold, max, events, end, phase-independent?
    let s = |k: u8, src: u8, st: St| Sig(c, k, src, st);
    // S1 flap: stop at 1000, active at 3000 (merges), stop at 4000 -> one event ended 4000.
    all.push(("S1 flap merges", 5000, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, a, Inactive)), (3000, None, s(1, a, Active)), (4000, None, s(1, a, Inactive))], 20_000, true));
    // S1b boundary: Active at 8,999 merges, Active at 9,000 (== deadline) is a new event, with no tick between.
    all.push(("S1b hold boundary", 5000, 600_000, vec![(0, None, s(1, a, Active)), (4000, None, s(1, a, Inactive)), (8999, None, s(1, a, Active)), (9000, None, s(1, a, Inactive)), (14_000, None, s(1, a, Active))], 30_000, true));
    all.push(("S2 two sources", 5000, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, b, Active)), (2000, None, s(1, a, Inactive)), (61_000, None, s(1, b, Inactive))], 100_000, true));
    all.push(("S3 per-source latch", 5000, 600_000, vec![(0, None, s(1, a, Active)), (600_000, None, Tick), (700_000, None, s(1, b, Active)), (710_000, None, s(1, a, Active)), (720_000, None, s(1, a, Inactive)), (730_000, None, s(1, a, Active))], 800_000, true));
    all.push(("S3b max during hold", 5000, 600_000, vec![(0, None, s(1, a, Active)), (598_000, None, s(1, a, Inactive)), (602_000, None, s(1, a, Active))], 700_000, true));
    all.push(("S4 lost closes", 5000, 600_000, vec![(0, None, s(1, a, Active)), (2000, None, Lost(c, a))], 10_000, true));
    all.push(("S4b lost keeps other source", 5000, 600_000, vec![(0, None, s(1, a, Active)), (0, None, s(1, b, Active)), (2000, None, Lost(c, a))], 10_000, true));
    all.push(("S4c lost during hold is a no-op", 5000, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, a, Inactive)), (2000, None, Lost(c, a))], 10_000, true));
    all.push(("S5 forward wall step", 5000, 600_000, vec![(0, None, s(1, a, Active)), (10_000, Some(7_200_000), s(1, a, Inactive))], 20_000, true));
    all.push(("S5b backward wall step", 5000, 600_000, vec![(5000, Some(5000), s(1, a, Active)), (6000, Some(1000), s(1, a, Inactive))], 20_000, true));
    all.push(("S6 stray stop", 5000, 600_000, vec![(0, None, s(1, a, Inactive))], 10_000, true));
    all.push(("S7 hold=0 never merges", 0, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, a, Inactive)), (1000, None, s(1, a, Active)), (1001, None, s(1, a, Inactive)), (1002, None, s(1, a, Active))], 10_000, true));
    all.push(("S12 reconnect inside hold re-joins", 5000, 600_000, vec![(0, None, s(1, a, Active)), (1000, None, s(1, a, Inactive)), (1500, None, Lost(c, a)), (2000, None, s(1, a, Active)), (3000, None, s(1, a, Inactive))], 20_000, true));
    // S10: 11 quick motion events exhaust the motion bucket (burst 10); the 11th Active is deferred, not dropped; person has its own bucket.
    let mut ev10: Vec<Ev> = Vec::new();
    for i in 0..11u64 { ev10.push((i * 100, None, s(1, a, Active))); ev10.push((i * 100 + 50, None, s(1, a, Inactive))); }
    ev10.push((1500, None, s(2, a, Active)));
    ev10.sort_by_key(|e| e.0);
    all.push(("S10/S13 per-kind bucket, deferred open", 0, 600_000, ev10, 20_000, true));
    all.push(("S3c latched source cannot reopen", 5000, 600_000, vec![(0, None, s(1, a, Active)), (610_000, None, s(1, a, Active))], 650_000, true));
    // Phase independence: every scenario under four tick schedules gives the same normalised records.
    for (name, hold, max, evs, end, indep) in &all {
        let base = norm(run(*hold, *max, evs, None, *end));
        if *indep { for p in [1u64, 7, 250, 997] { assert_eq!(base, norm(run(*hold, *max, evs, Some(p), *end)), "{name} differs at tick period {p}"); } }
        println!("{name}: phase independent (periods none/1/7/250/997)");
    }
    let r = |n: usize| { let (_, h, m, e, end, _) = &all[n]; run(*h, *m, e, None, *end) };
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
    let (_, h, m, e, _, _) = &all[13]; let early = run(*h, *m, e, None, 9_999); assert_eq!(early.iter().filter(|x| x.kind == 1 && x.change == "opened").count(), 10);
    let v = r(14); assert_eq!(opened(&v), 1); assert_eq!(closed(&v), vec![(600_000, Reason::MaxDuration)]); // the latch keeps A from reopening
    println!("S3c: a latched source's repeated Active does not reopen: ok");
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
for st, name in ((T, 'before oldest segment'), (T+100_000_000, 'inside recorded span'), (T+3_000_000_000, 'older than 30 d before newest')): ex(ins, 'cam-a', 1, 1, st, st+1000, 1, st+1000)
ex(ins, 'cam-a', 1, 1, T+10_000, None, None, T+10_000); ex(ins, 'cam-b', 1, 1, T, T+1000, 1, T+1000)
MAXAGE = 30*86400*1000; NOW = T + 4_000_100_000
r1 = 'DELETE FROM events WHERE ended_at_ms IS NOT NULL AND ended_at_ms < (SELECT MIN(s.started_at_ms) FROM segments s WHERE s.camera_id = events.camera_id)'
r2 = '''DELETE FROM events WHERE ended_at_ms IS NOT NULL AND ended_at_ms < (SELECT MAX(s.ended_at_ms) FROM segments s WHERE s.camera_id = events.camera_id) - :age
 AND (SELECT MAX(s.ended_at_ms) FROM segments s WHERE s.camera_id = events.camera_id) <= :now + 86400000'''
print('rule 1 removed', c.execute(r1).rowcount, '(closed, before the oldest segment; the open event and cam-b without segments are kept)')
print('rule 2 removed', c.execute(r2, dict(age=MAXAGE, now=NOW)).rowcount, '(older than newest segment end - 30 d, and not when the newest segment is in the future of wall now)')
print('rule 2 with a wall clock 3 days behind the data removed', c.execute(r2, dict(age=MAXAGE, now=T)).rowcount, '(suspended)')
print('left', c.execute('select camera_id, kind, ended_at_ms is null from events order by id').fetchall())
print('overlap list plan (lower bound started_at >= from - 3_600_000):')
for r in c.execute('EXPLAIN QUERY PLAN SELECT * FROM events WHERE camera_id=? AND started_at_ms >= ? AND started_at_ms < ? AND (ended_at_ms IS NULL OR ended_at_ms > ?) ORDER BY started_at_ms DESC, id DESC LIMIT 100', ('cam-a', T-3_600_000, T+1, T)): print('   ', r[3])
print('sweep plan:'); [print('   ', r[3]) for r in c.execute('EXPLAIN QUERY PLAN SELECT id FROM events WHERE ended_at_ms IS NULL AND updated_at_ms < ?', (T,))]
```
