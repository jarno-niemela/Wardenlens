# 0008. Live video, clips and the live-video WebSocket

- Status: proposed
- Date: 2026-11-29 (revised round 6, owner-authorised extra round; amended by #393 and #396, see Appendix B)
- Ticket: #274 (epic #17)
- Consumed by ADR 0013 (#279): the staging restream reads the HTTP live endpoint of section 4 (one HTTP/1.1 connection per stream, a viewer-role bearer token, the `wlnd` rules); ADR 0013 section 3 specifies the client for the "ingest: restream source (#328)" row and changes nothing in the endpoint.
- Amends: ADR 0004 section 2 (HTTP/2 is now negotiated on the TLS listener), section 8 (a new `wardenlens-live` crate; the
  clip planner goes into core, so the api crate gains no new dependency edge), section 9 (accept loop,
  connection budget, streamed bodies, `Origin`, and the pre-authentication bound of an HTTP/2 listener), and ADR 0002 "Consequences" (per-camera connection budget). Builds on
  ADR 0005 sections 2, 3 and 9 (segment layout, adoption parser). The login model (sessions, CSRF header, TLS
  configuration, `api.allowed_origins`) is the login ADR, ADR 0009 (`0009-ui-authentication-roles-csrf-and-mandatory-tls.md`, proposed, #275), referred to as
  "the login ADR". ADR 0007 (#273, merged) owns the event model, the event store and the event WebSocket; ADR 0010 (merged) owns the UI build.
- Amended by ADR 0015 (#372): section 8 (a tailnet peer is `Remote`; the class comes from the listener a connection arrived on, `remote.proxy_listen`, not from an address or a header; ADR 0015 section 4).
- Amended by ADR 0020 (#876): sections 6 and 7 (all API keys of one user are one principal; a change of a credential wakes the re-validation, about 2 s).
- Amended by ADR 0017 (#813): section 1 (the sub session of an analysed camera is held whenever the camera serves it) and section 10 (a filtered or pending event gives no recap); ADR 0017 sections 1 and 7.

Cameras are referred to by their ADR 0005 bitrate class, never by name (ARCH-7). Examples use `192.0.2.x`
(TEST-NET-1) or `*.invalid`. Crate facts come from files in the local cargo registry cache and `Cargo.lock`
(`axum-0.8.9`, `hyper-1.12.0`, `hyper-util-0.1.21`, `h2-0.4.20`, read on 2026-11-29); **no crate was installed,
downloaded or queried over the network for this ADR**, so facts about `tokio-tungstenite` that are not in `axum`'s
`Cargo.toml` are left for the implementing task to observe (Dependencies). The measurement used synthetic video only.

## Context

The plan document wants a live grid in the browser at about 1 s latency with no re-encoding (ADR 0003: main streams
are never decoded), recorded ranges and "motion recaps" cut from the recordings without re-encoding, and a
WebSocket that pushes events (ADR 0007 owns that one, `/api/v1/events/ws`). The ADRs so far fix a read-only API with
bearer tokens (ADR 0004), a hand-written accept loop with a 256-permit connection semaphore, 64 in-flight requests, a 30 s
handler timeout, a 64 KiB request body limit, and a body-streaming pattern with an idle timeout for downloads (ADR 0004
section 9, `recordings` module). Recordings are fMP4 segments (60 s target, 120 s hard maximum with the defaults) with
one `moof`+`mdat` per GOP (early-flushed at 16 MiB), `default-base-is-moof`, `tfdt` v1, PTS = DTS, no `sidx`, every
segment starting at a keyframe (ADR 0005 sections 2 and 3). The ingest crate delivers `core::video::Frame` (AVCC,
`is_keyframe`, 90 kHz timestamp, optional parameter sets, `discontinuity`) to the recorder through a bounded channel.

Owner rulings, binding:

> (2026-11-28) Live video: fMP4 over WebSocket for internet clients, and HTTP streaming on the local network.
>
> (2026-11-29, remote access) Tailscale is the recommended remote path (epic #371) and is allowed in every operating
> mode; how a tailnet peer is classed is decided by ADR 0015 (#371), section 8.
>
> (2026-11-29) HTTP only with TLS: no plain unprotected HTTP connection on anything that leaves localhost. Clarified:
> this applies to the **HTTP listener** (API, UI, HTTP live streaming, WebSocket upgrades). WebRTC is not removed.

So: **both transports are built**; they read the same hub, go through the same auth layer (SEC-10) and have the same
caps. Every non-loopback HTTP listener is TLS (in-process rustls, configured by the login ADR); plain HTTP exists on
loopback only. LAN clients use **HTTP/2 over TLS** for HTTP live streaming (ALPN `h2`); internet clients use fMP4 over
`wss`; a plain-HTTP loopback client (development, tools) may use HTTP live with the same caps. **Consequence for ADR
0004:** its "plain HTTP, no TLS in v1" decision and the "bind refuses anything that is not private" rule are amended by
the login ADR; a non-loopback bind without TLS is refused at config load (owned by the login ADR's task, not here).

Constraints: no decode or re-encode on any path; recording must never be slowed by a viewer; every limit bounded
(SEC-2/3); no secret in a URL; `unsafe` forbidden; the host has Chrome 158 for tests and the wasm toolchain (ADR 0010, Owner actions).

## Options

1. **fMP4 over HTTP streaming only** (a long-lived response read with `fetch` + MSE, and with the existing hyper client
   by staging). Pro: same auth, limits and pump as `/recordings/{id}/file`; backpressure from TCP/h2; no new
   dependency. Con: over HTTP/1.1 a browser opens about 6 connections per host, so a grid of live tiles starves every
   other fetch (the reason the LAN path is HTTP/2, section 4); some proxies buffer or time out long responses.
   **Kept for the local network, over h2 + TLS.**
2. **fMP4 over WebSocket only** (the plan's line). Pro: survives proxies and tunnels; message framing; a JSON side
   channel. Con: new dependency, an upgrade path through the accept loop, an `Origin` check, and the staging client would
   need a WebSocket client. **Kept for the internet path.**
3. **Both, one hub, one handler core** (the owner ruling). Cost: two thin adapters over one subscriber abstraction; one
   test matrix with the transport as a parameter. **Chosen.**
4. **LL-HLS.** Rejected: about 3 requests per part, blocking playlist reload, a second packaging layer, and 2-3 s typical
   latency; it buys CDN compatibility we do not need.
5. **WebRTC. Deferred, not rejected** (owner, 2026-11-29): it is a planned **third transport over the same hub**,
   designed in spike #341 (p2). Its signalling runs over this HTTPS/WSS listener and its media uses DTLS-SRTP. This ADR
   leaves room for it: the subscriber cursor is transport-neutral (it points at access units in the retained window, and
   a window entry exposes the bare AVCC access unit as a zero-copy slice for RTP packetisation, section 1); the live caps
   count **every** transport together (section 7), keyed by class and principal, not by transport; `capabilities.transports`
   is an open list. Nothing else here assumes only two transports. WebRTC is gated by the operating mode (#343, ADR 0014). Any TURN or STUN
   use it needs is gated by the same operating mode, and no ICE server is contacted unless the mode allows it.
6. **One multiplexed WebSocket carrying JSON push and all video** (the plan's single socket). Rejected: head-of-line
   blocking, one backpressure domain, a custom multiplex framing, per-stream caps become impossible to state. Video gets
   one socket per stream (section 5); the event socket stays ADR 0007's. **This refines the plan line "Live video goes as
   fMP4 over WebSocket" and the owner should see it.**

## Decision

### 1. Pipeline: one hub per stream, transport-neutral subscribers

> Amended by ADR 0017 (#813): the analysis holds the sub lease of an analysed camera whenever the main stream runs and the camera serves both (ADR 0017 section 1), so its sub hub is
> mostly there before a viewer comes. Its release starts no linger time. The first viewer after the linger time gets a new session if that of the analysis has no video (#822).

```
ingest Frame --(supervisor try_send)--> recorder channel --> recorder thread (TeedSource) --> recorder (original, unchanged)
                                                           \--(byte-budgeted try-send of a copy, never waits)--> LiveHub(camera, stream) --cursor--> HTTP/2 body | HTTP/1.1 body (loopback)
                                                              \-cursor--> WebSocket binary messages (wss)
                                                              \-cursor--> WebRTC (later, #341)
```

- **Crate and ports.** A new adapter crate `wardenlens-live` (depends on core, mp4 and tokio `sync`/`time` only; no
  dependency on recorder, ingest or api). Core gets, all generic (ADR 0004 convention, never `dyn`):
  `trait LiveSource { type Subscription: LiveSubscription; fn subscribe(&self, &CameraId, Stream, Mode) -> impl Future<Output = Result<Self::Subscription, LiveError>> + Send; }`,
  `trait LiveSubscription { fn init(&self) -> &LiveInit; fn next(&mut self) -> impl Future<Output = LiveItem> + Send; }`
  with `LiveInit { mime: String /* video/mp4; codecs="avc1.PPCCLL" */, init_segment: Bytes /* ftyp+moov */, width: u16, height: u16 }`,
  `LiveItem::{Fragment(LiveFragment), End(LiveEndReason)}`, and a port for the on-demand sub session,
  `trait SubSessionControl { fn acquire(&self, &CameraId) -> impl Future<Output = Result<SubLease, SubSessionError>> + Send; }`
  (the lease releases on drop; the cli implements it over the ingest supervisor).
  Errors, one variant per cause (ERR-6): `LiveError { NoSuchCamera, NoSuchStream, CodecUnsupported, BFramesUnsupported, SourceUnavailable,
  ShuttingDown }` (`lagged` is not a subscribe error: it is `LiveItem::End(LiveEndReason::Lagged)`), `SubSessionError { NotConfigured, Unavailable, ShuttingDown }`. Pure types: `Stream { Main, Sub }`,
  `Mode { All, Keyframes }`, `ClientClass { Local, Remote }`, `LiveLimits`, `LiveEndReason` (`Restarted`, `Lagged`, `SourceLost`, `Auth`, `Shutdown`; not ADR 0007's event `EndReason`).
- **Tee that cannot hurt recording and cannot grow without bound.** The supervisor sends **straight into the
  recorder's channel**, as before the tee existed, and the recorder's own thread pulls frames through a wrapper
  (`TeedSource` in the cli). After it takes each frame the wrapper offers a **clone** to the hub with `try_acquire` and
  `try_send`, which **never wait**, and then returns the original **unchanged** to the recorder (the recorder consumes
  the original, so the live copy is a real copy; **the charge below is taken before the clone is made**, and a frame that cannot be charged is never cloned). There is **no
  forwarding task between the supervisor and the recorder** (round 2: such a hop made the supervisor drop recorder
  frames on a ready burst and doubled the recorder path's buffer). The contract with the supervisor is unchanged: the **supervisor**
  drops a frame when *its* channel is full (and reports a discontinuity); the **tee never drops a frame the recorder would
  have received**, because the offer never waits and returns the original to the recorder whatever its outcome. The hub offer is
  bounded in **bytes**: `live.tee_bytes` (default **24 MiB** per hub, range **18 to 128 MiB**) is a
  `tokio::sync::Semaphore` whose permits are bytes. Each frame is charged **`len + 256` B** (a per-frame overhead for the
  queue slot, the `Frame` struct and the `Bytes` header; 256 B is a conservative round number, to be checked by the
  counting-allocator test). The charge (`try_acquire_many`) travels with the frame through the tee channel and the
  hub's held-back slot. **Release rule:** the hub holds each frame back by one frame (it needs the next frame's time for the
  duration, section 2); the held-back frame keeps its charge, the **next** frame's charge is acquired on arrival (so two
  frames are charged at once), and the held-back frame's charge is released when its fragment has entered the window (or is
  discarded). Hence the **minimum**: `tee_bytes` >= 2 x (`MAX_FRAME_BYTES` + 256) + 1 MiB slack = 17 MiB, **rounded up to 18 MiB** (above the formula), otherwise two
  maximum frames could never be charged together and the tee would freeze; config load refuses a smaller value. The tee
  budget covers the tee channel, the staged copy, the pump's frame in hand and the held-back frame. A frame that cannot be
  charged is dropped for live and counted as a loss (below). **Parameter sets are carried forward**: ingest sends `params`
  only on the first frame and when they change, so a dropped frame's `params` (a few hundred bytes, **charged outside the
  byte budget** and bounded by `MAX_PARAM_SET_BYTES`) are **kept by the tee and attached to the next frame it delivers**, the
  pattern of the supervisor's owed parameters; a newer `params` replaces the kept one. After a loss the tee **sets `discontinuity` on the next frame it delivers** (the supervisor's pending-discontinuity pattern), so the hub learns that frames are missing even though it never saw the drop. The hub never awaits the recorder; the recorder never awaits
  the hub. **Oversize frame** means a frame whose charge exceeds `live.tee_bytes`; the range makes that unreachable for
  frames the ingest crate delivers (it already drops frames over `MAX_FRAME_BYTES` = 8 MiB with a discontinuity), so
  oversize is a defence, handled as a loss.
- **The retained window is the only store of fragment data.** There is no `broadcast` channel carrying fragments. The hub
  holds two deques under one mutex plus a `watch` of the newest seqs: `frames: VecDeque<Entry>` with `Entry = { seq, tfdt,
  duration, is_sync, bytes: Bytes, au_offset, pushed_at: Instant }` (`bytes` is the complete live fragment, `moof`+`mdat`,
  and `bytes.slice(au_offset..)` is the bare AVCC access unit, zero-copy, for WebRTC), and **`keys: VecDeque<KeyEntry>`**
  with `KeyEntry = { key_seq, tfdt, duration, bytes: Bytes, pushed_at }`, the **keyframe view** (section 3) with **its own
  sequence space** (`key_seq`, which is also its `mfhd` number) and its own cursor type. Fragments are `Bytes`: shared,
  refcounted and not copied per socket (one exception, section 5). An all-frames subscriber holds a cursor in `seq`, a
  keyframes subscriber a cursor in `key_seq`; a cursor older than the first retained entry of its own deque ends with `lagged`
  (lag rule (a), per space). Key views are **built only while at least one keyframes-mode subscriber exists**, **once per keyframe and then reused**
  (shared `Bytes`, never rebuilt per subscriber), so the second copy is not paid when nobody uses it. **The current GOP takes
  precedence over a key view**: a key view that would not fit in `W` is **not built** and never evicts the current GOP
  (keyframes subscribers then wait for the next keyframe), and **after an overrun a keyframes joiner waits up to one GOP**
  for the next key view.
- **Window rule: a hard cap.** `W` = `live.window_bytes` (default **24 MiB**, range **18 to 128 MiB**: at least
  2 x (`MAX_SAMPLE_LEN` + 108) + 1 MiB slack, rounded up to 18 MiB, so one maximum keyframe and its key view always fit) is a **hard** cap on the
  bytes of **both deques together**: every retained entry, the current GOP and the key views included. **Before every
  push**, the hub evicts the oldest entries, in whole GOPs for `frames` (a GOP is useless to a joiner once its keyframe is
  gone) and oldest-first for `keys`, while *retained bytes + incoming bytes > W*. Time never relaxes this: the check is on
  bytes at every push, whatever the media clock says (a camera can send timestamps that advance by one tick per frame, or
  all-intra frames at link rate).
  - **A GOP overrun ends only the all-frames cursors.** If the **current GOP alone** would exceed `W` (or the entry bound, or
    the age bound below), the hub ends every **all-frames** subscriber with `restarted`, drops that GOP's `frames` entries,
    and does **not** end the epoch: the epoch, the init segment and the **keyframe view continue** (each keyframe still
    produces a `KeyEntry` with the next `key_seq`/`mfhd` and its own `tfdt`), so a keyframes subscriber stays connected
    across the overrun. All-frames publishing resumes with the next GOP; if that GOP overruns too, so does the cycle, which
    is why the player rule below exists. A player that sees `restarted` three times within 60 s switches that tile to
    `mode=keyframes` and stays there; the effective `W` is reported in `GET /api/v1/live/capabilities` (`live_window_bytes`)
    so the UI can tell the operator to raise it.
  - Two further bounds apply to every push, handled the same way: `live.window_max_entries` (default **4096**, range
    256-65536) and a **monotonic age** bound `live.window_max_age_secs` (default **30**, range 5-120): an entry older than
    that by `Instant` is evicted, and a current GOP older than it is an overrun. **Config coherence** (refused at config load):
    `window_max_age_secs` > `window_min_ms` + 3.5 s and > `source_stall_secs`.
- **Window rule: the time target.** `live.window_min_ms` (default **3000**, range 1000-10000) is a **target below the cap,
  never a floor**. GOPs older than the target are evicted even when the cap is not reached: after each keyframe the oldest
  GOP is dropped while the window without it still spans at least `window_min_ms` of media **before** the current GOP
  begins. So the steady state is about *bitrate x (3 s + one GOP)* per hub, not `W`; `W` is the worst case.
- **Epoch and loss are different.**
  - *Epoch end* (every subscriber's stream ends, the window is cleared, the next epoch starts at the next keyframe with
    `tfdt` 0 and `mfhd` 1): only an **SPS/PPS or codec change**, a **source stall of more than `live.source_stall_secs`**
    (default **10 s**, range 3-60, monotonic clock; reason `source_lost`), a parameter change (including one carried forward after a tee drop, below), a B slice, or process shutdown (a GOP that breaks `W`, the entry bound or the age bound is **not** an epoch end: it ends only the
    all-frames cursors, above). MSE cannot change codec parameters mid-stream, so
    a new init segment means a new connection. **The hub keeps the last known parameter sets across every epoch end except a
    parameter change** (which replaces them): ingest sends `params` only once and on change, so after a stall (or B-slice hold, or
    any other end) that resumes **without** params, the next epoch's init segment is built from the kept ones.
  - *Loss* (an RTP-loss `discontinuity` with unchanged parameters, a frame the tee could not charge, an oversize frame):
    the hub **drops frames until the next keyframe** and keeps the epoch. **The last frame published before the loss spans
    the gap**: its `duration` runs to the `tfdt` of the keyframe that ends the loss, so there is **no `tfdt` jump and no hole
    in the MSE buffer**; the viewer sees the picture freeze for the dropped interval and then continue, with no reconnect.
    (That frame is held back until the keyframe arrives; during a loss nothing newer exists to show anyway.) A subscriber
    joining during the dropped interval gets the window's valid prefix and then waits for the next keyframe.
    **A parameter change is never lost to a tee drop.** The tee keeps a dropped frame's `params` and attaches them to the next
    frame it delivers (above). The hub, on a frame whose `params` differ from the current ones, **ends the epoch** and starts
    the next one at the **next keyframe, using those params** for the new init segment; a non-keyframe that carries them
    is dropped (a loss) with its params held until that keyframe. Viewers rejoin with the new init segment within one GOP.
    (Round 4 wrongly relied on "the next keyframe that brings parameters", which never comes: parameters are sent only on
    change.)
  - *Clock.* The live `MediaClock` instance is **never reset within an epoch** (it is a new instance per epoch). The
    recorder's clock differs: it resets at a discontinuity (ADR 0005 section 2). Live `tfdt` therefore keeps counting real
    media time through a loss, and does not equal the recorder's per-segment time.
  - *Client backoff rule.* A client that gets an end or an error reconnects after a jittered backoff of 0.5 s doubling to 8 s;
    the backoff **resets to 0.5 s once a connection has delivered media for at least 10 s**, and not otherwise.
- **B slices are sticky.** As in the recorder (`HoldReason::BFramesDetected`), a frame that `core::video::contains_b_slice`
  reports ends the epoch and the hub refuses to publish until the process restarts; PTS = DTS is a precondition. New
  requests for a hub in that state are answered **`422` with the fixed code `b_frames_unsupported`** (not `503`: retrying does not help).
- **Which hubs run.** The `main` hub is a free tap of the stream the recorder already ingests, always on. The `sub` hub
  needs a second RTSP session per camera (risk 1). It is **on demand**: the first subscriber acquires a `SubLease`, the
  last release starts a `live.sub_linger_secs` timer (default **30 s**, range 5-600). A handler waits at most
  `live.sub_start_secs` (default **8 s**, range 2-30; twice the longest GOP in ADR 0002 plus session setup) for the init
  segment and first keyframe **before** sending a response head or accepting an upgrade; on timeout it answers `503`
  with `Retry-After: 5` (`source_unavailable`). **The main hub follows the same rule** when its camera has no source (the
  recorder's source is down): `503` + `Retry-After: 5` after 8 s. The wait holds a live permit (bounded by 8 s).
- **Codec.** H.264 only (ADR 0002). HEVC is out of scope: `422 codec_unsupported`.
- **Join and lag.** A new subscriber gets the init segment, then the window from the **current GOP's keyframe** (for a
  keyframes subscriber, the latest key view), read **entry by entry through its cursor** (the burst is not a pre-built
  buffer), then live fragments. A subscriber is **`lagged`** when (a) its cursor falls off its deque, or (b) **after the join
  burst has completed** (its cursor has reached the head seq that existed at join) the **media time still to deliver**,
  `head.tfdt - (cursor.tfdt + cursor.duration)`, i.e. measured to the end of the fragment in flight, exceeds
  **`max(3 s, duration of the current GOP)` continuously for `live.lag_persist_secs`** (default **3 s** of monotonic time,
  range 1-10). The persistence rule means a camera pause that steps the media clock forward at once (a 5 s RTP step) does
  not mark every viewer lagged: the trail collapses as the cursor catches the new head before the interval elapses. The
  join burst is **excluded** from (b) and has its own bound: it must drain within `live.join_burst_secs` (default **10 s**,
  range 2-30) or the stream ends `lagged`. So the 3.5 s GOP join cannot cause a false lag, and a **stale** reader (inside
  the window, only slower than the stream) is ended in bounded time: a reader taking 90 % of the media rate loses 0.1 s per
  second, so its trail reaches `max(3 s, GOP)` after `10 x max(3 s, GOP)` of wall time (35 s for a 3.5 s GOP) and it is
  ended `lagged` `live.lag_persist_secs` later (38 s).
- **All time bounds use the monotonic clock** (`Instant`/`tokio::time`), never the wall clock, so a stepped host clock cannot
  stall or mass-expire streams.

> **Implementation note (#411, `wardenlens-live`).** Three rules the text above leaves open, as built:
> (1) **A keyframes joiner takes the latest existing key view** (it does not wait a GOP after an overrun):
> the key deque survives an overrun by design, so its newest entry is valid, and waiting would only delay a
> still. (2) **Key views make room before an overrun.** Under the hard cap `W` the current GOP wins over the
> key views: before the hub declares a GOP overrun (also with an empty all-frames window, and after an
> overrun, for the held frame) it drops the oldest key views, so `retained <= W` holds after every push;
> a keyframes reader that did not keep up then ends `lagged`. A view is built only after the GOP's own room
> is settled. (3) **The key writer is fed only while a keyframes subscriber exists** and is reset (views
> cleared) when none does, so the first view a keyframes subscriber receives is `mfhd` 1 with `tfdt` 0 and the
> default 2 s duration (section 3); the all-frames `mfhd` and `tfdt` are a separate space. **A view's `tfdt` is
> relative to the key writer's own epoch** (0 at the first keyframe it is fed), which overrides section 3's "the
> keyframe's"; a view that is not built gives its `mfhd` number back, so a reader sees 1, 2, 3 without a hole.

### 2. Fragmenting live: one fragment per access unit

- A live fragment holds **one sample**: `moof` (mfhd, traf: tfhd, tfdt v1, trun, one sample) + `mdat`, written by the
  existing `mp4::Fragment::write(sequence, base_media_time, &[sample], out)`; no new box code. Overhead is 100 B `moof`
  + 8 B `mdat` header = **108 B per frame**: 22-26 kbit/s at 25-30 fps, 0.25 % of the highest-bitrate main stream and
  about 11 % of the lowest (0.19 Mbit/s, ADR 0005's static-scene VBR case). Accepted.
- The reason is latency (section 9): a fragment cannot leave before it is complete, so a per-GOP fragment adds up to a
  GOP and the first frame took 1.46-1.55 s instead of 61-177 ms.
- `tfdt` is the 90 kHz media time within the epoch (first frame = 0) from an instance of the core `MediaClock` fed the
  same frames as the recorder's (ADR 0005 section 2). A sample's `duration` is the difference to the next frame's time,
  so the hub holds each frame back by one frame; the last duration repeats if the epoch ends. `mfhd` sequence counts
  from 1 per epoch.
- `Content-Type` and the WebSocket `init` message carry `video/mp4; codecs="avc1.PPCCLL"` (lowercase hex of
  `profile_idc`, constraint flags and `level_idc` from `SpsInfo`).

### 3. Keyframes-only mode (cheap idle tiles)

`mode=keyframes` sends the init segment and only the keyframes. It has **its own fragments** (the `keys` deque of section 1): when a keyframe arrives and a keyframes subscriber exists, the
hub also builds a keyframe-view fragment (a second `Bytes`, counted in the hard window cap `W`), with its own `mfhd` sequence
(1, 2, 3, ... per epoch, independent of the all-frames sequence) and its own `tfdt` (the keyframe's). The sample duration
is the **actual interval to the previous keyframe** measured by the hub (initially 2 s), clamped to 0.5-5 s, so a
**varying GOP** is followed one GOP late: a shorter real interval overlaps (MSE replaces the tail), a longer one leaves
a gap the live-edge policy seeks over. The tile shows a still that refreshes once per GOP; no decode, a few percent of the
bitrate. It has the same B-slice and loss rules (a keyframe after a loss starts a clean view). Playback behaviour of the
clamped durations in Chrome is **not measured**; the player task has an acceptance test (section 11).

### 4. HTTP transport (local network): HTTP/2 over TLS

`GET /api/v1/cameras/{id}/live?stream=main|sub&mode=all|keyframes`. Defaults: `mode=all`; `stream=sub`, **or `main` when
the camera has no sub stream configured** (the response says which in `Wardenlens-Live-Stream`); an explicit
`stream=sub` for a camera without one is `404`.

- **TLS and HTTP/2 are required off loopback.** The TLS listener (in-process rustls, the login ADR) offers ALPN
  `h2` then `http/1.1`. It is served by `hyper_util::server::conn::auto::Builder` **without** `http1_only` (ADR 0004
  section 2 said HTTP/2 is never negotiated; this amends it, and `server-auto` already compiles `h2` 0.4.20).
  **`http2().timer(TokioTimer::new())` must be set**: without a timer hyper's h2 keep-alive and timeouts do not run (the
  same trap ADR 0004 section 9 records for `header_read_timeout`). WebSocket upgrades stay on HTTP/1.1:
  `enable_connect_protocol` is **not** called. The loopback plain listener stays `http1_only`.
- **Connection-level bounds are owned by the accept loop, ticket #344 (cross-ADR ruling R3), for h1 and h2 alike**, and
  this ADR relies on them instead of restating them: a write pending more than 10 s fails the connection (the **write
  stall**); an h2 connection with **no open stream for 30 s** gets `GOAWAY` and is closed (the **h2 idle** bound, which
  replaces the idle and slow-header bound ADR 0004 section 9 gave h1, that h2 would otherwise drop); a **deadline for the
  first `HEADERS`** on a new connection; h1 keep-alive idle stays 10 s. The 30 s of the h2 idle bound run from the later of the last stream's end and the last response `DATA` frame h2 wrote after it (#704: a body is polled to its end when h2 has buffered it, not when it has sent it; what is buffered is up to 400 KiB **plus the last chunk polled**, which for a single-chunk body is the whole body); a `PING` ack does not restart it. **Residuals, bounded by the ADR 0004 connection cap (256 permits)**: a peer that sends a cheap request every under-30 s, or that grants one byte of flow-control window every under-30 s to a response tail (a window drip: each byte out restarts the clock, so about 30 s times the tail's bytes), holds its connection for as long as it likes; a stream held at window 0 before its body is polled is held as long (as before #704). Live, upgraded and download responses are exempt
  from #344's total response deadline but **not** from the write stall. The TLS handshake timeout is owned by ADR 0009.
  The ADR 0004 / #68 stuck-connection test (300 stuck connections while recording continues) is **extended to an idle h2
  connection and a slow-`HEADERS` connection**.
- **Why h2:** h2 multiplexes every live tile and every other `fetch` on one connection, so the HTTP/1.1 limit of about 6
  connections per host cannot starve the UI. An HTTP/1.1 connection is still served (tools, loopback) and capabilities
  recommend `ws` for it (section 8).
- **h2 parameters** (on `Builder::http2()`):
  - *Receive windows are small*, because the server receives almost nothing: the largest request body is the 64 KiB limit
    of ADR 0004 section 9. `initial_stream_window_size` **64 KiB**, `initial_connection_window_size` **256 KiB**,
    `adaptive_window` **false**. (Round 2 set these large, backwards: a receive window is what an unauthenticated peer may
    park in server memory, 2 MiB x 256 connections; it does not help video, which flows the other way.)
  - *Outbound backpressure* is the **peer's receive window** (Chrome advertises a large one, so a stalled tile can have
    that much in flight), plus `max_send_buf_size` **400 KiB** (hyper 1.12 server default, stated), plus the one-slot pump
    channel, plus the **write-stall bound** (#344, and the pump's own `live.write_timeout_secs`, default **5 s**, range
    1-30, on every send). The memory term is in section 7.
  - `max_concurrent_streams` **16, fixed (not configurable)** (the per-principal live cap of 16 counts streams
    across all of a principal's connections, and a **server-side per-connection media-stream budget of 12, with a live sub-cap of 10**, keeps streams free for ordinary requests and for clips, recaps and downloads, below), `max_frame_size` **32 KiB**,
    `max_header_list_size` **16 KiB**, `max_pending_accept_reset_streams` **20**, `keep_alive_interval` **20 s** with
    `keep_alive_timeout` **10 s** (#704 amends *who* judges it, not the values): hyper sends the `PING` every 20 s, but
    its own timeout, counted from the moment the `PING` is queued, cut a steady slow reader of a large body (the `PING`
    waits behind the buffered body in the kernel's socket buffers, so the ack is late by the buffered bytes over the
    reader's rate, about 10 s of it being enough; no fixed timeout is safe). hyper's timeout is therefore a **ten-minute
    backstop**, and the accept loop's own check decides. It watches the connection's bytes: the server's output for the
    `PING` request and for accepted writes, the peer's input for the **ack of that `PING`** (a `PING` frame with the `ACK`
    flag and the payload the server sent; hyper sends no second `PING` while one is unanswered, so no other byte answers
    it). The peer is **dead** when 10 s have passed since the latest of: the `PING` was *written*, the socket accepted a
    write, any byte came from the peer; or, once response `DATA` has gone out, 30 s (the h2 idle bound) after the last
    `DATA` write (the `PING` can sit behind the buffered tail of a body that the reader is still reading, and h2 has
    nothing left to write to show it). A connection whose writes progress is never cut by the keep-alive; one that does
    not read cannot make writes progress for long (the kernel buffer fills, and the 10 s write stall ends it). A quiet
    open stream (nothing to write) with a silent peer is cut 10 s after its first unanswered `PING`, 30 s after the last
    byte from the peer (30 s after the last `DATA` write, if that is later); **a peer that goes on sending bytes without the ack defers the verdict for as long as the bytes
    come, 10 s after the last one, and the backstop ends it ten minutes after the `PING`**. The backstop is safe for a
    steady reader only while its `PING` waits behind less than ten minutes of the reader's rate: the bytes ahead of it sit in
    **both ends' socket buffers** (the server's send buffer, 4 MiB autotuned at most, plus 16 KiB of TLS plaintext; the client's
    receive buffer, `tcp_rmem` up to 6 MiB) and in flight, so about 10 MiB at most; that is no fixed rate bound, and a reader
    slower than that buffered total over 600 s (about 17 KiB/s) can be cut (a residual below). **Residuals** (each bounded by the ADR 0004
    connection cap): a *drip reader* that takes a few bytes every under-10 s keeps its writes progressing and is held for
    the body size divided by its rate; a *steady reader with more than ten minutes of its own rate buffered ahead of the
    `PING`* (in both ends' socket buffers and in flight) is cut by the backstop, ten minutes after the `PING`, though it is
    reading; a server writing a slow trickle into a dead peer's socket buffer, and a frozen application whose kernel still
    acks, are both ended at about 10 min 20 s at most: hyper's `PING` goes out within 20 s (`keep_alive_interval`) and is never
    acked, so the ten-minute backstop closes the connection (TCP's `tcp_retries2`, about 15 min, and the buffer-fill write
    stall can only come first); a steady reader whose kernel buffer holds more than 30 s of its rate at the end of a body is
    closed by the h2 idle bound while it reads (the idle bound above, which #704 narrowed but did not remove); and a steady
    reader **cut in the middle of a body** (#737): when the socket buffering holds the reader's whole flow-control window, the
    reader grants window once half of it is consumed, and half the window is more than about 30 s of the reader's rate, no
    write progresses meanwhile, and the keep-alive (the `PING` plus 10 s, or the last `DATA` write plus 30 s) cuts the reader
    at about 31 s. Measured with a 64 KiB window at 1 KiB/s and with a 1 MiB window at 16 KiB/s
    (`tests/adv_704_r3.rs`, which pins the cut); `main` and the earlier rounds of #704 behave the same. A related fact: Linux reports a TCP socket
    writable only after about a third of its send buffer has drained, so a blocked writer is not woken by the first bytes read.
  - *Pre-authentication bound (an ADR 0004 section 9 amendment).* Before authentication a peer can open
    `max_concurrent_streams` streams on each connection, each with up to 16 KiB of headers: at most **256 connections x 16
    streams x 16 KiB** of headers plus the **256 KiB connection receive window** (request bodies) per connection, that is
    **256 x (16 x 16 KiB + 256 KiB) = 128 MiB** of pre-auth memory, plus the connection state. Requests wait for a `ConcurrencyLimit`
    slot (64 in flight, ADR 0004 section 9) **before** auth runs, so the wait is bounded: **a request that has waited 10 s
    for a slot is answered `503` with `Retry-After: 5`** and its stream freed (`api.slot_wait_secs`, default 10, range 1-60).
- **Per-connection media-stream budget, live sub-cap and the `use_ws` / `connection_busy` fallbacks (amended by #393).** 16
  concurrent streams equal the per-principal live cap, so a full grid would leave nothing for logout, writes and ordinary
  `fetch`es, and a grid that filled the whole budget would leave nothing for clips, recaps and downloads, which have no
  WebSocket fallback. The server therefore counts HTTP **media streams** **per connection** (it sees a connection shared by
  several tabs) with **two limits**:
  - the **media-stream budget** `live.max_media_streams_per_connection` (default **12**, range **3-12**; the h2
    `max_concurrent_streams` is **fixed at 16 and not configurable**, so at least 4 streams stay free for ordinary requests),
    which counts **live streams, clip responses, recaps and recording downloads together** (each also occupies a stream);
  - inside it the **live sub-cap** `live.max_live_streams_per_connection` (default **`min(10, budget - 2)`**, so the default
    is 10 at the default budget and shrinks with a smaller budget; range **1-10**), which counts
    **only live streams**, so **at least 2 slots of the budget are always left for clips, recaps and downloads** however
    many live tiles are open. Config load refuses a sub-cap that exceeds the budget minus 2 (error naming both keys).

  Admission is decided on **one atomic word** that holds both counts (`live`, `total`) and is updated with a single
  `fetch_update`, so concurrent requests cannot overshoot either limit and the two checks cannot disagree: a **live**
  request is admitted only if `live < sub-cap` **and** `total < budget`; a **clip, recap or download** only if `total <
  budget`. Refused: a live request gets **`503` with the fixed code `use_ws`**, a clip, recap or download **`503` with the
  fixed code `connection_busy`**, each with **`Retry-After: 5`**, and no permit is taken. (Check order: section 6 rule 4.)
  - **Where the guard lives (amended by #393).** The per-connection guard is a field of the **response body** (the body
    type that wraps the pump's channel receiver), and it is released **when hyper drops the body**. A guard held by the
    request would be wrong: the request is gone when the handler returns. Releasing on body drop is also what makes a
    **stalled** stream release only when the R9 connection abort ends the connection (above).
  - **Abort and reopen is a race, stated (amended by #393).** hyper 1.12 drops the body of a stream the peer reset **only
    when that stream's task is next polled**, so the counter can still hold the aborted stream when the player reopens it.
    The guarantee "abort one at the limit and the reopen stays on HTTP" is therefore **not** made. The reopen either
    **stays on HTTP or is refused `use_ws` and falls back to `wss`**; it **never surfaces an error to the user**, and the
    test asserts exactly that (section 11). The same race applies to the **per-principal cap** (section 7), whose permit
    the pump releases once the dropped body closes its channel: a reopen can get `429` once, and the player then waits `Retry-After` and retries with the
    section 1 backoff (it is not an error either).
  - **Player behaviour.** The player opens at most `live_streams_per_connection` HTTP tiles per connection to begin with
    (10 by default; the rest over `wss`), and `503 use_ws` moves that tile to `wss`. **After each `503 connection_busy` on
    a clip, recap or download, the player (and the UI API client for the same requests) retries up to 3 times per request,
    waiting the larger of `Retry-After` and 1 s before each retry. Before each of those retries the player moves one of
    THIS PAGE's HTTP live tiles to `wss`** (aborting its fetch, which frees a slot when hyper drops the body). The budget is
    per **connection**, and a connection is shared by every tab of the browser and by any other client behind a proxy, so a
    page cannot see or move another tab's tiles. **A page with no HTTP live tile of its own** (the other slots are held by
    another tab, or by other users behind an h2 reverse proxy, risk 5) **moves nothing and simply waits out `Retry-After`
    within the same 3-retry bound**, then reports the error. The retried request may itself hit the abort race above and
    get another `connection_busy`; that is what the bounded retry is for. Coordinating tabs (a `BroadcastChannel` asking
    the tab that holds the tiles to move one) is a possible follow-up, not required by this ADR.
  - **Capabilities.** `capabilities.limits` reports **both numbers**: `media_streams_per_connection` (12) and
    `live_streams_per_connection` (10; this key keeps its name but now means the **live sub-cap**; before #393 it was the
    single combined cap of 12 and the config key was `live.max_streams_per_connection`, which is **renamed** to the two keys
    above because a key named after live streams also counted clips and downloads). WebSocket streams are separate
    connections and do not count.
- **First-`HEADERS` deadline:** this ADR requires **10 s** of #344 (a connection that has not sent its first `HEADERS` in 10 s is closed).
- **A live stream is counted against the live caps, not against connection permits**: one h2 connection holds one of the
  256 permits however many streams it carries.
- **One owner of the HTTP live permit: the pump task; every server deadline aborts the connection (cross-ADR ruling R9).**
  The handler returns the response once the head is built and moves the live permit, the subscription and the body's
  `Sender` into **one pump task**. The pump `select!`s on `Sender::closed()` (the body was dropped by the peer or the
  connection), the next hub item, the write timeout and the idle-media bound.
  - *Why the pump cannot cut an h2 stream itself.* hyper 1.12 **stops polling a response body while a chunk waits for h2
    stream capacity**, so neither a body error, nor dropping the `Sender`, nor an application `RST_STREAM` can end a stalled
    stream, and the chunk (and every fragment it pins) stays in memory until the connection goes away.
  - *Rule (R9).* On a **write timeout** (`live.write_timeout_secs`), on a **lag end that the peer does not take** within that
    timeout, and on any other server-side deadline (the same applies to **clip and download** responses over h2), the pump
    calls **#344's per-connection abort handle** (a request extension): `GOAWAY`, then a hard close **1 s** later; on h1
    (loopback) the same handle closes the connection. The pump **releases its permit only when #344's handle signals that the connection task has ended** (guaranteed within 1 s by
    the hard close), so there is no overshoot of one `P` beyond the aborted connection, and the permit and the pinned memory are
    freed within `write_timeout + 1 s` even while the camera is stalled. Nobody relies on an app-initiated `RST_STREAM`. #344 owns the handle and its test (a
    zero-window stream that acks pings has its connection closed within deadline + 1 s and its memory freed).
  - *Cost, stated.* Aborting the connection ends **every** stream on it (the other tiles, other fetches); the client
    reconnects with the section 1 backoff. A reader that stalls only a clean end (lag) costs the same.
  - **Idle media.** As for the WebSocket, a live stream that has carried **no media for 60 s** (`live.idle_media_secs`,
    default 60, range 20-300) ends with the final `wlnd` box, code 3 (`source_lost`), and then a clean EOF.
  - The body holds no **permit** (that stays with the pump); it holds only the per-connection media-stream **guard** of
    this section, which is a counter slot, not an owner of the stream, so there is no second owner to race.
- Response `200`, `Content-Type: video/mp4; codecs="..."`, `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`,
  `Wardenlens-Live-Stream`, `Wardenlens-Live-Mode`; no `Content-Length`. Body: init segment, then fragments. The reader
  parses `size`+`type` of each box and reassembles (HTTP chunks and h2 DATA frames do not align with fragments); the
  server writes one fragment per body frame.
- Unknown or duplicate query key, bad value, a query over 256 bytes: `400`. Unknown camera: `404`. **`HEAD` on `live`, `live/ws`, `clip`
  and `recap` is `405`** (a framework that maps `HEAD` to the `GET` handler would otherwise open a stream and take a permit).
- **End reason on HTTP: the final `wlnd` box.** Before a clean EOF the body ends with one small box of type **`wlnd`**: an
  8-byte box header (size 9, type `wlnd`) and **one byte, the end-reason code of the section 5 table** (1 `restarted`, 2
  `lagged`, 3 `source_lost`, 4 `auth`, 5 `shutdown`; the 60 s idle-media end is `source_lost`). **The player's box reader
  strips `wlnd` and never passes it to MSE**; it stops reading and reports the code. **An EOF without a `wlnd` box**
  (a connection abort, R9, or a crash) **counts as `source_lost`**.
  **Unknown boxes and bounds (amended by #393).**
  For forward compatibility the player **skips** a box whose type it does not recognise (anything but `ftyp`, `moov`,
  `moof`, `mdat`, `wlnd`) without passing it to MSE, **provided its size is within the bound**; it **refuses** (ends the
  stream as `source_lost`) a box of **size 0** (to-end-of-file), **size 1** (a 64-bit `largesize`), **any size from 2 to
  7** (smaller than the 8-byte box header itself; so every size below 8 is refused), or **larger than
  `MAX_SAMPLE_LEN` plus the box overhead** (a `moof` is at most 100 B, the `mdat` header 8 B; the bound is
  `MAX_SAMPLE_LEN + 4 KiB`, the same as the WebSocket's outbound binary bound). A `wlnd` of another size, or a code outside
  1-5, also ends the stream as `source_lost`. **After `wlnd` the reader expects EOF**: any trailing byte (an unknown box
  included) counts as `source_lost` too. A table test covers each refused size and the skipped unknown box (section 11).
  The player's fallback counts (`restarted`, `lagged`) therefore work identically on
  HTTP and on the WebSocket. The client reconnects (section 1 backoff rule) and may learn more about the cause from the
  **REST camera state** (`GET /api/v1/cameras/{id}`), not from the event socket: ADR 0007 only reserves health and storage
  message names, and this ADR depends on none of them. A write the peer does not take within the write timeout is handled by the R9 connection abort above.
  **The number of skipped boxes has no bound (decided in #396).** An endless run of unknown boxes keeps the player reading,
  but a skipped box is dropped as soon as it is complete, so the reader holds at most one box and the chunk in hand, and
  closing the tile aborts the `fetch`. For the player a bound would protect against nobody: this server never sends an unknown box,
  and a hostile one also serves the page's own code. That reason does not hold for the other reader of this endpoint, the staging
  restream; there the idle limit, which counts frames, ends such a stream (ADR 0013 section 3.5). Test: after 1000 unknown boxes the reader's buffer holds only the incomplete
  box (`crates/wardenlens-ui/src/stream/boxes_tests.rs`).

### 5. WebSocket transport (internet): video only

One route, `GET /api/v1/cameras/{id}/live/ws?stream=&mode=`, an HTTP/1.1 upgrade (RFC 6455) on the TLS listener (`wss`),
or on loopback (`ws`): binary messages carry fMP4, text messages carry JSON control. **It is not the event socket.**
ADR 0007 owns `/api/v1/events/ws` (JSON only, its own 4 KiB outbound cap, its own key `api.event_ws_max_connections`
bounded 1 to 64, close on any client data frame). This ADR defines no push protocol and reuses none of ADR 0007's
limits for video; the video socket has its own route, limits, backpressure and caps. Shared with ADR 0007's task only:
axum's `ws` dependency, `serve_connection_with_upgrades`, the hand-off of the permit into the upgraded task, and
self-observed shutdown (the task watches the stop token and ends its stream).

- **Subprotocol.** The client must offer `Sec-WebSocket-Protocol: wardenlens.v1`; the server selects it, otherwise `400`.
  A `wardenlens.v2` would be negotiated by the same header.
- **No compression** (`permessage-deflate` is not offered).
- **Inbound limits (security).** `WebSocketConfig`: `max_frame_size` = `max_message_size` = **4 KiB**, so neither one big frame
  nor many continuation frames can reach 64 MiB (the library default for `max_message_size`); `read_buffer_size` **4 KiB**;
  `accept_unmasked_frames` false. The client may send only control frames (pong, close). **Any client data message
  (text, binary, or a continuation) closes with `1008`**, matching ADR 0007 section 9.
- **Outbound limits.** One send at a time: the task awaits each `send` (write + flush) before taking the next fragment.
  `write_buffer_size` **128 KiB** (the buffer the library fills before it writes; not the memory bound); `max_write_buffer_size`
  **`MAX_SAMPLE_LEN` + 8 KiB** (= the outbound binary bound + 4 KiB; about 8 MiB: one maximum message fits and a second cannot
  queue). *Amended by #304 round 2:* the first text (one `MAX_SAMPLE_LEN` + 4 KiB) was checked against the library as it asked,
  and the library **refuses a maximum message at that value**: it refuses a frame when `frame.len() + queued > max`, and the
  overhead is the frame header (at most 10 bytes) plus one queued pong (at most 127 bytes). The value is therefore raised by 4 KiB,
  and `B_ws` in section 7 follows. The test `a_maximum_message_fits_the_write_buffer_and_a_second_cannot_queue` pins both
  sides to the byte. Outbound binary is at most `MAX_SAMPLE_LEN + 4 KiB`
  (8 MiB + 4 KiB); outbound text at most 4 KiB. This write buffer is the one place a fragment is **copied** (the library
  copies the message into its buffer), so the per-socket term of the memory formula uses it. The pump holds one fragment `Bytes` in hand while it
  sends.
- **Keep-alive (aligned with ADR 0007 section 9).** The server pings every **20 s** and closes with `1001` if no pong arrives within **10 s**. A video
  socket that has carried **no media for 60 s** (a stalled hub with a source that is not yet `source_lost`) sends
  `end` with reason `source_lost` **and then closes `1000`** (amended by #393; before it closed `1001` with no `end`, so the
  player's `source_lost` accounting differed from HTTP, whose idle end is the `wlnd` code 3)
  (`live.idle_media_secs`, default 60, range 20-300). `1001` stays for shutdown and for a pong timeout.
- **Close codes.** `1000` normal end (the `end` message carries the reason), `1001` **shutdown** or pong timeout (an idle-media end is `1000` after `end` `source_lost`),
  `1008` policy (a client data frame, origin, transport class), `1009` too big, `1011` internal, `1013` overload or
  lag (retry allowed), `4401` credential expired or revoked (log in again). **A slow client that has hit the write stall or
  the write timeout is dropped without a close frame** (the socket is already not accepting writes), as in ADR 0007.
  (`1002` is not used: a malformed frame is the library's close.) Shutdown is self-observed: the task watches the stop
  token, sends `end` with reason `shutdown` and closes `1001`.
- **Video socket messages.** After the upgrade: one text message
  `{"v":1,"type":"init","mime":"video/mp4; codecs=\"avc1.PPCCLL\"","width":W,"height":H,"stream":"main|sub","mode":"all|keyframes"}`,
  then binary message 1 = `ftyp`+`moov`, then one binary message per fragment (message boundary = fragment boundary).
  The end is `{"v":1,"type":"end","reason":"restarted|lagged|source_lost|auth|shutdown"}` (the **end-reason table**: code 1 `restarted`, 2 `lagged`, 3 `source_lost`, 4 `auth`, 5 `shutdown`; the same codes are the `wlnd` byte of section 4) then a close (**`1013` after a `lagged` end**, `1001` after `shutdown`, `4401` after `auth`, `1000` otherwise). The JSON Schema of
  these text messages is committed as `crates/wardenlens-api/live-ws.schema.json` and a test checks it against the Rust types (cross-ADR
  ruling R4; ADR 0007 does the same for the event socket). The file lives inside the Docker build context, under `crates/` (ruling R5), never under `docs/`.
- **Permit hand-off (correction).** hyper 1.12's `UpgradeableConnection` resolves at the `101`, so the connection permit of
  ADR 0004 section 9 is **freed at the upgrade**, not when the socket ends (the round-1 text, and ADR 0010's repeat of it,
  were wrong). Therefore the **WebSocket permits (live-stream permit and connection permit) are moved into the
  `on_upgrade` task** and held until it ends; a test (section 11) opens `cap + 1` sockets and asserts the last is refused
  and that closing one frees exactly one slot.

### 6. Authentication, CSRF and credential lifetime (all media routes)

Every route in this ADR goes through the same auth middleware as every other (SEC-10): a bearer token in `Authorization`,
or the session cookie of the login ADR. **A credential in the URL (query or path) is never accepted**; the trace layer
already redacts `Cookie` and `Authorization`. A bearer-token caller is not a browser with ambient credentials and is
unaffected by the rules below.

**Credential lookups (amended by #396).** The authentication of every route in this ADR is a credential lookup on the
request path, so in form A (a blocking store call) it takes one of the **16 lookup permits of the single semaphore of
ADR 0007 section 9**, inside that section's 2 s deadline (else `503` with `Retry-After: 5`); this ADR adds no semaphore
of its own. The 30 s re-validations below take the same permits, from the share reserved for authenticated callers (ADR
0007 section 9, amendment #490). The outstanding form-A lookups of the **whole process are therefore at most 16**,
however many streams, clips and downloads are open; the 128 of section 7 adds nothing to it. (Outside the permits, a
stalled store would hold one more blocking thread per long-lived response.) Tests:
`crates/wardenlens-cli/src/wiring/index/tests/ticket_420.rs` and `ticket_490.rs` (the count stays within 16 through a
stall).

(Cookie `Secure` and HSTS are keyed on the scheme of the browser-facing public origin, never on loopback; ADR 0009 owns this, cross-ADR ruling R6.)

A cookie is attached by the browser to cross-site requests too, and `<video>`, `<img>` and `<a>` GETs carry no `Origin`,
and `Sec-Fetch-Site` is only sent to secure origins, so on its own it proves nothing. For a **cookie-authenticated**
request:

1. **HTTP routes** (`live`, `clip`, `recap`, `recordings/{id}/file`, `live/capabilities`) require the **CSRF request
   header of the login ADR** (cross-ADR ruling R2: the UI client attaches it to **every** request it makes, and the server
   **requires** it on unsafe methods and on exactly this set of cookie-authenticated media GETs). A cross-site page cannot set
   a custom header without a CORS preflight, which the API never grants. Missing or wrong is `403` with the bare error body.
   The UI therefore reads media with `fetch` into MSE or a `Blob`, **never `<video src>` or `<img src>` with a cookie**, and
   its CSP `media-src` is `blob:` only.
2. **`live/ws`** (a browser cannot set headers on a `WebSocket`) follows **the Origin rule of the login ADR (cross-ADR
   ruling R1), which this ADR cites and does not restate differently**: the allowed set is the listener's configured public
   origin(s) plus `api.allowed_origins`, compared on (scheme, ASCII-lowercased host, effective port), **never on the request
   `Host` header alone** (DNS rebinding); a present `Origin` must be in the set; a cookie-authenticated upgrade **requires**
   `Origin`; a bearer-token client may omit it. `null`, a malformed value or more than one header is `403`.
3. **When `Sec-Fetch-Site` is present** (any cookie-authenticated request) it must be `same-origin` or `none`; `same-site`
   and `cross-site` are `403` (a page on another port of the same host is same-site, so same-site is refused). The claim
   that browsers send it on every upgrade is **not** relied on: rules 1 and 2 stand alone.
4. **Order of checks: auth, then the transport class (`403 transport_not_allowed`, section 8), then origin/CSRF header, then the per-connection media-stream budget (`use_ws` / `connection_busy`, section 4), then the per-principal cap, then the global cap.** A refused request
   never holds a permit (the caps are taken last, after every cheap refusal).

**Credential lifetime (the re-validation follows ADR 0007 section 9 exactly, for live streams, WebSockets, clip responses and
recording downloads).** Every **30 s** a long-lived response re-validates its credential through the verifier, **in its own
task** (never on the pump, so a slow verifier cannot stall media), with a **5 s timeout** per call. The check is
**read-only** (no sliding expiry, no `last_used` touch). Only a **definite revoke or expiry** ends the stream (`4401` on a
WebSocket, a clean EOF on HTTP live, an R9 connection abort or truncated body for a clip or download in flight); a verifier
**error or timeout** is not a revoke: it is counted, and **three consecutive failures** end the stream with `1011` (WebSocket) or
an abort (HTTP). A token revoked with `wardenlens token revoke` therefore stops a stream within 30 s, and a download too
(`recordings::download_segment` gains the same task, plus the media-stream guard of section 4 and the per-principal download cap of section 7; one downstream task owns all three, Downstream tasks).

### 7. Caps, memory and slow clients (relative to ADR 0004's 256 permits)

Each class has its own semaphore, acquired **after** every cheap refusal (section 6 rule 4) and released when the pump or
the upgraded task ends. Live caps count **every transport together** (HTTP, WebSocket, later WebRTC).

| class | key (default; range) | per principal key (default; range) | note |
|---|---|---|---|
| live video streams (all transports) | `live.max_streams` (32; 1-64) | `live.max_streams_per_principal` (16; 1-32) | |
| of which `remote` clients | `live.remote_streams` (8; 0-32) | `live.remote_streams_per_principal` (4; 0-16) | partitions bandwidth, not security |
| `/api/v1/events/ws` (ADR 0007) | `api.event_ws_max_connections` (ADR 0007; 1-64) | `api.event_ws_per_principal` (ADR 0007; `min(4, api.event_ws_max_connections)`; 1-16) | not set here; counted in the invariant; a per-principal value above the maximum is refused at config load (amended by #396) |
| clip responses (section 10) | `clip.max_concurrent` (4; 1-8) | `clip.max_concurrent_per_principal` (2; 1-4) | |
| recordings downloads | `api.max_downloads` (8; 1-32) | `api.max_downloads_per_principal` (4; 1-16) | `recordings::MAX_DOWNLOADS` becomes the first key; the per-principal cap is new here (none exists today) |
| HTTP media streams per **connection** (section 4) | `live.max_media_streams_per_connection` (12; 3-12): live + clip + recap + download | `live.max_live_streams_per_connection` (10; 1-10): live only; at most the budget minus 2 | not a permit class and not in the 128 invariant: it bounds one h2 connection, not the server; renamed from `live.max_streams_per_connection` by #393 |

*Principal* is the **token id for a bearer** and the **user id for a session** (ADR 0007 section 9). Refusal over the
per-principal cap is **`429`**, over a global cap **`503`**, **both with `Retry-After: 5`** and the bare error body; for a
WebSocket before the upgrade. Check order: **section 6 rule 4** (auth, transport class, origin/CSRF, per-connection media-stream budget, per-principal, global).

**Invariant**, validated at config load by a pure core function: the sum of **every WebSocket and live class total**
(live streams, event sockets, clips, downloads) must not exceed **128**, half of the 256 connection permits. With the defaults
and the largest legal event bound (64): 32 + 64 + 4 + 8 = 108. (h2 streams do not use connection permits; they are counted in
the same sum so the rule stays simple and conservative.) A per-principal value above its total, or a window, tee or other
value outside the ranges in this ADR, is refused at config load with an error naming the key.

**Memory bound** (no site counts; a stalled stream's pins are freed within `write_timeout + 1 s` by the R9 abort). Let `H` be the number of hubs (at most two per camera), `S` the live streams at the cap
(`live.max_streams`), and name every term:

- `W` = `live.window_bytes`, the **hard** window cap (default 24 MiB): every retained entry, the current GOP and the
  keyframe-view fragments included (section 1).
- `T` = `live.tee_bytes` (default 24 MiB, minimum 18 MiB): the tee channel, the staged copy, the pump's frame in hand **and the
  held-back frame**, each charged `len + 256` B and held until its fragment is in the window (section 1).
- `P` = the **pin term per subscriber**: the bytes a subscriber can keep alive **even after the window evicted them**,
  because a fragment is a shared `Bytes` and outlives its entry while any clone exists. Slots, by transport:
  - **h2:** five slots of at most `MAX_SAMPLE_LEN` each: (1) the pump's fragment in hand, (2) the one-slot channel, (3) the
    body frame hyper holds while it waits for capacity (**not polled**, R9), (4) the chunk h2 has accepted into the stream's
    send buffer (whole chunks may exceed `max_send_buf_size` by one chunk), (5) the previous chunk still being flushed:
    `P_h2` = 5 x `MAX_SAMPLE_LEN` = 40 MiB (the 400 KiB `max_send_buf_size` is inside slot 4's slack). The counting-allocator
    test reports the slot count it observes; the ADR value is an upper bound.
  - **h1 (loopback tools, and an h1 client on the TLS listener):** it queues the same way: pump in hand, channel slot, the
    body frame hyper is writing, the chunk in hyper's write queue: `P_h1` = 4 x `MAX_SAMPLE_LEN` = 32 MiB.
  - **ws:** the pump's fragment in hand (`MAX_SAMPLE_LEN`) + the library's write buffer, a **copy**,
    `max_write_buffer_size` = `B_ws` = `MAX_SAMPLE_LEN` + 8 KiB: `P_ws` = 2 x `MAX_SAMPLE_LEN` + 8 KiB, about 16 MiB (the two
    are set to agree in section 5; amended by #304 round 2, was 4 KiB). It is `max_write_buffer_size`, not the 128 KiB
    `write_buffer_size`, that bounds what one slow reader pins. `P_ws` stays below `P_h2` and `P_h1`, so the totals of this
    section that take the largest transport are unchanged.
  - `P` = the largest of the transports in use (`P_h2` when h2 is on).

`M <= H x (W + T) + S x P`

With `MAX_SAMPLE_LEN` = 8 MiB: `H x 48 MiB + S x 40 MiB`, for `S` = 32 about **1.25 GiB** of subscriber pins on top of
the hubs. This is a **worst case in which every viewer is stalled holding a maximum-size frame**; a normal frame is tens of
KiB and the steady state of a hub is about *bitrate x (3 s + one GOP)* (section 1), far below `W`. The
counting-allocator test (section 11) asserts the bound with these named terms, and a test stalls every subscriber
and checks the pin term. (A site that wants a lower worst case lowers `live.max_streams`, `window_bytes` or `tee_bytes`.)

**Slow clients.** The hub never waits for a subscriber. A subscriber is `lagged` when its cursor leaves the window, or
(after its join burst) trails the head by more than `max(3 s, current GOP)` of media time, or does not drain its join
burst within `live.join_burst_secs` (section 1); a stale reader is therefore ended in bounded time, not only when it falls
off the window. The transport write has a **write timeout** (`live.write_timeout_secs`, default 5 s): a fragment the peer
does not accept in that time ends the connection (a WebSocket is dropped **without a close frame**; on HTTP the pump
aborts the whole connection through #344's handle, **R9**, because an h2 stream cannot be cut from the app); #344's
10 s write stall bounds the same at the connection level. **All of these timers use the monotonic clock.**

### 8. Local or remote: who may use which transport

> Amended by ADR 0015 (#372): a tailnet peer is `Remote`, and its class comes from the listener the connection arrived on (ADR 0015 section 4).

The client **picks** the transport; the server **classes** the peer and **enforces** one rule: a `Remote` client may not use
HTTP live (`403 transport_not_allowed`); a `Local` client may use both. Both use the same auth, hub and caps.

- **Peer address.** `ClientClass::Local` when the address is in `live.local_networks`, default **loopback, RFC 1918
  (`10/8`, `172.16/12`, `192.168/16`), IPv6 unique-local `fc00::/7` and link-local (`169.254/16`, `fe80::/10`)**, with
  CGNAT `100.64.0.0/10` not local and a **global IPv6 address `Remote` unless an operator adds its prefix**. **Tailnet
  peers** (the Tailscale IPv4 CGNAT range `100.64.0.0/10` and the Tailscale IPv6 ULA prefix **named in ADR 0015 (#371) and
  Tailscale's documentation, not repeated here**; the recommended remote path of epic #371, allowed in every operating mode)
  are classed as decided by **ADR 0015; the default is `Remote`**. **The tailnet prefixes are checked first, before
  `live.local_networks`**, because the Tailscale IPv6 prefix lies **inside** the unique-local range `fc00::/7` that the local
  list contains, and would otherwise be classed `Local`. A request proxied by the local `tailscaled` (`tailscale serve`)
  **arrives from loopback** and is classed
  through `api.trusted_proxies` as ADR 0015 specifies, which the forwarding rules below then apply to. An IPv4-mapped
  IPv6 address is classed by its IPv4 form. The classifier is the pure core function of ADR 0004 section 9, configured by
  the list.
- **Forwarded requests.** The address is the TCP peer (`ConnectInfo`) unless the peer is in `api.trusted_proxies` (default
  empty). Rules: (1) **any forwarding header (`Forwarded`, `X-Forwarded-For`, `X-Real-IP`) from a peer that is not a trusted
  proxy makes the request `Remote`** (a same-host proxy or tunnel is the usual source: peer loopback, header present);
  (2) from a trusted peer the address comes **only** from `X-Forwarded-For`: **multiple header lines are joined in order**,
  split on commas, scanned from the right, entries that are trusted proxies skipped, the first other entry is the client
  (an **all-trusted chain uses the leftmost entry**), and any malformed entry makes the request `Remote`; (3) `Forwarded` and
  `X-Real-IP` are **ignored for the address** but their presence from a trusted peer without `X-Forwarded-For` makes the
  request `Remote`, and `Forwarded` alongside `X-Forwarded-For` also marks it `Remote` (we cannot reconcile two syntaxes).
- **Why fail-safe.** It is not a security boundary (both transports authenticate alike). Misclassifying a remote client
  as local only lets it use HTTP too, still authenticated and counted; misclassifying a local client as remote only
  forces it onto the WebSocket, which always works. The remote pool partitions bandwidth, not security.
- **Discovery.** `GET /api/v1/live/capabilities` (authenticated; CSRF header for cookies) returns
  `{"client_class":"local|remote","tls":true|false,"http_version":"h2|http/1.1","transports":["http","ws"],"recommended":"http|ws","streams":["main","sub"],"modes":["all","keyframes"],"limits":{"live_streams":32,"live_streams_per_principal":16,"media_streams_per_connection":12,"live_streams_per_connection":10,"remote_streams":8,"remote_streams_per_principal":4,"h2_max_concurrent_streams":16,"live_window_bytes":25165824,"clip_max_span_secs":300,"clip_max_bytes":536870912,"recap_max_secs":30,"recap_window_secs":600}}`.
  `limits` are the effective configured values. `recommended` is **`http` only on an h2 connection and `ws` for every
  plain-HTTP/1.1 connection**, loopback included (simple, and an h1 page would otherwise hit the browser's per-host limit of
  about 6 connections with several HTTP tiles); a `Remote` client is always told `ws`. `transports` is an open list (`webrtc` joins it with spike #341).
  *Amended by #570 (the route is built):* the document describes **this request**: `http_version` is the version the accept
  loop's connection parsed (exactly `h2` is `h2`; every other version is `http/1.1`, the fail-safe that makes the advice `ws`)
  and `tls` is whether that connection completed a TLS handshake (a request that reached the router with no accept-loop
  handle reports `false`). The route sits in the route table as a viewer `GET` with the CSRF header for a cookie caller (rule 1
  above) and is `503` when live settings or clip settings are missing (the effective limits are then unknown, so none are
  guessed). `transports` lists what **this client** may use: `["http","ws"]` for a `Local` client and `["ws"]` for a `Remote`
  one, whom HTTP live answers `403` (the example above is the `Local` document). `limits` holds twelve keys, each read from the
  configuration the routes enforce with (`live_streams_per_connection` is the derived sub-cap, `h2_max_concurrent_streams` the
  fixed 16, and `clip_max_span_secs`, `clip_max_bytes`, `recap_max_secs`, `recap_window_secs` the `ClipLimits`). The player
  asks once per page and reads two values only, each validated alone: `recommended` (`http` or `ws`, and one of the
  document's own `transports`) and `limits.live_streams_per_connection` (1 to 10); a value that is missing or invalid is not
  set, and the player detects as before (the Performance API's protocol, and the refusals).
  *Amended by #570 round 2 (precedence and its limits).* The player reads its own `nextHopProtocol` in three states:
  **multiplexed** (`h2`, `h3`), **HTTP/1** (a positive `http/1.0` or `http/1.1`) and **unknown** (empty, or any other
  value). Precedence: `recommended: ws` always wins; `recommended: http` applies **unless the page positively read
  HTTP/1.x**; with no advice the page's reading decides as before #570 (only multiplexed opens HTTP tiles; unknown is
  detected like HTTP/1, so `ws`). A page's class `remote` (it was refused HTTP) still means `ws` whatever the advice. The
  reason is the hop: behind `api.trusted_proxies` the document's `tls` and `http_version` describe **the proxy's hop to
  the server** (a TLS-terminating proxy reports `tls: false`, and a re-encrypting proxy whose TLS upstream negotiates `h2`
  reports `h2` while the browser speaks HTTP/1.1 to the proxy; the plain listener has no h2c, ADR 0009 section 8.5), not the browser's connection, so only the page can know that its own connection is HTTP/1.x
  and has the browser's pool of about 6 connections per host to protect; the server's `http` advice may only move a
  page that could not tell. **A document is kept for the life of the page** (nothing in it is per user).
  *Amended by #717 (the failure cache).* **A failure is kept only for the session it happened under**: a `401` or `503`
  answer, a timeout, a network error or a body that is not JSON makes every tile detect, as before #570, until the session
  changes. (A `200` whose JSON is not the document is an answer, not a failure: it is the server's, it would be the same
  next time, and it is kept like a document: nothing known.) The session is the CSRF token of the signed-in session
  (`None` when signed out), held as a redacting `Secret` so that no `Debug` output of the cache can show it: a sign-in
  after a `401`, or any other new token, asks again at once, without a page load. A **transient** failure (a `5xx` or
  `429`, a network error, the 5 s timeout) is also asked again after a backoff of **10 s** on the next tile that asks; the
  timeout **aborts** the fetch (an `AbortController`), so a retry never overlaps the request it follows and a hung server
  holds no connection. A failure that cannot change (a `401`, another status, a body that is not JSON) is not retried
  under the same session. **A session gets at most two fetches** (the first and one retry), counted **per session** over
  the last four distinct sessions seen, so a server that keeps failing is asked a bounded number of times even when another
  key (the signed-out `None` of a disposed tile) comes in between; a new session starts again at one. Beyond four distinct
  keys the oldest is forgotten and starts again, but each new key needs a new CSRF token, which only a sign-in makes. Only the fetch in flight
  settles the cache (a ticket per fetch), so the late report of an earlier fetch cannot end a retry. A document that
  arrives from a retry reaches the live grid's recap window (#618) too: the grid registers for it and takes it when it is
  known, not only from the first answer. The rules are the pure `stream::capabilities_cache::Cache`; the browser tests are
  `tests/capabilities_717.rs` (the session change, with the page's clock frozen) and `tests/adv_717_r1.rs` (the backoff).
  `limits.recap_max_secs` is the cap the recap route really applies,
  `min(recap.max_secs, clip.max_span_secs)` (`ClipLimits::recap_cap_secs`, one accessor used by the route and the
  document), not the raw configured value.
  *Amended by #618 (the page reads the recap window).* The live grid reads `limits.recap_window_secs` from the same
  capabilities document (the first fetch, or a later retry that delivers it, #717): a whole number of seconds from 1 to 3600 (the top of `recap.window_secs`; from 60 since #724) sets the window inside which an amber
  tile asks for a recap; a value that is missing, null, zero, negative, not an integer or above 3600 is ignored and the
  600 s default is used (`motion::RECAP_WINDOW_FALLBACK_MS`). The user's window still bounds it from above.
  *Amended by #724 (the window and a late or failed answer).* The page's lower bound is **60** (the bottom of `recap.window_secs`,
  as the server enforces it), not 1: a value the server could not have configured is not believed (fail-closed, as before: it is
  ignored and the 600 s default is used). The grid holds every recap fetch until the first capabilities fetch has **settled**
  (answered or failed; it is bounded by the 5 s timeout), because a window shorter than 600 s would otherwise be asked for an
  event the server refuses. **A late answer may update the window only**: the timeout aborts the fetch, so nothing arrives
  after it, but a fetch that failed is asked again by the grid itself once, after the 10 s backoff (within the two fetches per
  session of #717, so a server that keeps failing is asked a bounded number of times), and a document from that ask sets the
  window of an amber tile that is already on screen. The grid does nothing else with it: it never moves a stream that is
  running, and a tile that connects afterwards reads the document as it reads any other (#717). The browser tests are
  `tests/recap_window_724.rs`.
- **Client live-edge policy** (also what the measurement used; the player task keeps it): `sourceBuffer.mode = 'segments'`;
  every 100 ms, if `currentTime` is outside the buffered range or more than 1.0 s behind its end, seek to `end - 0.15 s`
  (this also hops loss gaps); `playbackRate = 1.1` while more than 0.4 s behind, else 1.0; `play()`; every 10 s
  `remove(0, min(currentTime, newest end) - 10)` (#685, below; not exercised by the 14 s measurement; the player task tests it). Player rules (the player
  task tests each): **it stops a tile by aborting its `fetch`** (`AbortController`), never by pausing the reader, so no body is left
  unread; **it aborts every live fetch when the page is hidden or frozen (`visibilitychange`, `freeze`) and reopens on
  visible** (a background tab must not hold live permits); it opens at most `live_streams_per_connection` (the live sub-cap, 10) HTTP tiles and the rest
  over `wss` (a `503 use_ws` moves that tile to `wss`; a `503 connection_busy` on a clip, recap or download moves one of this page's HTTP tiles (if any) to `wss` and retries, section 4); after **3 `lagged` ends within 5 minutes** a tile falls back to `sub`,
  then to `mode=keyframes`; after 3 `restarted` within 60 s it switches to keyframes mode (section 1).
  *Amended by #685 (a stalled stream is seeked at most once).* The seek rule above runs on every tick, and on a stream that
  has stopped delivering it fired about five times a second: the buffer does not grow, the playhead keeps running past the
  end of the newest range, "outside the buffered range" holds, and each seek back to `end - 0.15 s` decoded a frame again
  (`getVideoPlaybackQuality().totalVideoFrames` rose on a frozen picture; CPU on a phone during a camera outage). Measured
  in Chrome 158 on the page the player runs in (listeners installed as soon as the tile exists, a sample on every animation
  frame; the plain hub, 2.0 s of media): after the one startup seek (to 1.85 s, about 40 ms after the tile exists) there is
  **no `waiting` and no `stalled` event, `readyState` stays 4, the video is not paused, no frame is decoded (the count stays
  at 6), and `currentTime` runs on at 1 s/s past the end without limit** (2.04 s at 340 ms, 7.71 s at 6.0 s, against an end
  of 2.0 s). Only a page that watches the video's frames behaves otherwise: with a `requestVideoFrameCallback` pending,
  Chrome holds the playhead 0.03 s before the end (1.96 to 1.97 s), `readyState` drops to 2 and one `waiting` fires about
  250 ms in (still no `stalled`). The policy now remembers the end of the newest range at its last seek and **does not seek
  again while the end is still that one** (the same within 1 microsecond; an end that moved in either direction, including
  a trimmed or replaced buffer, is a new one). It seeks again only when new media has moved the end *and* the existing rule
  (outside the buffered ranges, or more than 1.0 s behind the end) still holds; a playhead at or inside the end, or within
  1.0 s of it, is never seeked, as before. The playback rate while a seek is held is 1.0. A stall stays visible by the
  existing rules and nothing else: the picture freezes (the last frame stays painted, no new frame is decoded), no event of
  its own marks it (a page that does not watch the frames sees none), and the tile keeps its state (the connection is still
  open, so `data-stream-state` is `playing` until the server ends the stream or the session loop's own rules reconnect).
  **The trim follows the media, not the playhead:** because the playhead now runs on past the end of a stalled stream, the
  10 s rule above would, after about 20 s of stall, remove everything buffered (measured: 0 ranges after 22 s). The cut is
  therefore `min(currentTime, end of the newest range) - 10 s` (`stream::edge::trim_before`), so the newest 10 s of media
  always stay buffered; with the playhead at or behind the end the rule is unchanged. The pure policy is
  `stream::edge::decide_remembering`; the browser tests are `tests/stall_685.rs` (no seek and no frame once the one seek
  has landed) and `tests/adv_685_r1.rs` (the old policy is caught by that bound; a 22 s stall keeps the newest range).

### 9. Measurement: latency of both transports in headless Chrome

Question: what does each transport add between the hub and the glass, and what does per-GOP fragmenting cost? Host:
Chrome 158.0.8127.36 (`/usr/bin/google-chrome`), ffmpeg with `libx264`, Python 3.14 stdlib, 4 cores, **loopback,
plain HTTP/1.1 and plain `ws`**. The full harness (a throwaway kept in a `mktemp -d` directory under the session
scratchpad and **deleted afterwards**) is inlined in Appendix A so it can be rerun. For each presented frame it computed
`latency = (performance.timeOrigin + expectedDisplayTime) - hub_arrival_time_of_that_fragment` (`requestVideoFrameCallback`;
server and browser share the host clock; the first 30 % of each 14 s run is discarded), so it measures **hub to glass**;
camera, RTSP and ingest are not in it. TLS, h2 and many clients were **not** measured (risk 3).

Commands (synthetic source, no camera, no real video; `run.sh` and the scripts are in Appendix A):

```
ffmpeg -loglevel error -re -f lavfi -i testsrc2=size=1280x720:rate=25 -c:v libx264 -preset ultrafast \
  -tune zerolatency -bf 0 -g 50 -profile:v high -pix_fmt yuv420p -video_track_timescale 90000 \
  -movflags +empty_moov+default_base_moof+frag_every_frame -f mp4 pipe:1     # per access unit
  # per GOP: replace frag_every_frame with frag_keyframe
google-chrome --headless=new --no-sandbox --disable-gpu --user-data-dir=<mktemp dir> --no-first-run \
  --disable-background-networking --disable-component-update --disable-sync \
  --autoplay-policy=no-user-gesture-required http://127.0.0.1:<random port>/
./run.sh http|ws au|gop          # one 14 s run; prints one JSON line
```

Runs: **per AU, 3 runs per transport**, plus one pilot HTTP run before them (ttff 123, p50 413, p95 605 ms, kept for
honesty, not in the table). **Per GOP, 6 runs per transport**: the first three printed only the (invalid) arrival-based
estimate, the next three the start-inferring estimate described below. Milliseconds:

| transport | fragment | ttff | p50 | p95 | max | samples/run |
|---|---|---|---|---|---|---|
| HTTP chunked | per AU | 177, 141, 92 | 368, 438, 367 | 383, 629, 381 | 387, 662, 392 | 248-262 |
| WebSocket binary | per AU | 69, 61, 67 | 363, 364, 360 | 378, 377, 372 | 386, 392, 378 | 256-257 |
| HTTP chunked | per GOP (2 s) | 1479, 1462, 1483, 1520, 1480, 1538 | unusable | unusable | unusable | 5 (runs 1-3), 26-32 (runs 4-6) |
| WebSocket binary | per GOP (2 s) | 1508, 1519, 1496, 1553, 1529, 1513 | unusable | unusable | unusable | 4-5 (runs 1-3), 28-31 (runs 4-6) |

Reading:

- **Per access unit, both transports give the same steady latency, about 360-370 ms at p50 and below 400 ms at p95**
  (one HTTP run had a p95 of 629 ms, a transient not reproduced in the other two; the pilot's 605 ms p95 was similar).
  The floor of about 335 ms is the player policy (hold 0.15-0.4 s behind the buffered end), one 40 ms frame and the
  compositor, not the transport. Both are well inside the plan's "about 1 s".
- HTTP's time to first frame was 92-177 ms against 61-69 ms for WebSocket; the harness's `Uint8Array` concatenation is a
  likely cause, so this is **not** evidence about the transports. A join burst of up to a GOP was in play in both.
- **Per GOP is rejected:** the first frame appears after about 1.5 s. The per-frame latency of runs 1-3 matched only the
  one frame per fragment that has an arrival record (5 samples), and runs 4-6 inferred the stream start from the first
  fragment and gave 26-32 samples with p95 1.72-1.85 s and negative minima: both are recorded as **unusable**; the
  argument rests on the time to first frame and on the structure (a frame cannot leave before its GOP ends).
- Not measured, so open: TLS, HTTP/2 (the LAN path now), a throttled or lossy link (no `tc` without root), many
  simultaneous clients, `mode=keyframes`, a real camera's variable frame rate, Chrome on a real GPU.

### 10. Clips, recaps and range playback (no re-encoding)

> Amended by ADR 0017 (#813): a filtered or pending event is not eligible for a recap (ADR 0017 section 7).

A **clip** is a range of whole recorded fragments, concatenated, with `mfhd` and `tfdt` rebased.

- **Route.** `GET /api/v1/cameras/{id}/clip?from=<rfc3339>&to=<rfc3339>` (the listing's format, `+` as `%2B`; there is **no
  `max_ms`**, it is dropped). Both required. **`to` is clamped to now first**; then `from < to` (else `400 empty_range`, which includes a `from` in the future) and `to - from` at most `clip.max_span_secs` (default **300**, range 10-900) else `400 span_too_long` (a span over the cap is refused, never truncated);
  no recording in range `404`. Response `200 video/mp4` (init segment, then fragments) with `Content-Length` (computed
  from the plan), `Content-Disposition: attachment` only with `?download=1`, and the headers `Wardenlens-Clip-Start-Ms`,
  `Wardenlens-Clip-End-Ms` (UTC Unix ms of the first and last included fragment's media start and end; **wall time of a fragment = its segment's `started_at_ms` + (fragment `tfdt` - segment first `tfdt`) x 1000 / 90000, rounded down for starts and up for ends**; **all of this arithmetic is checked** (`checked_mul`/`checked_add`, or `u128` with a checked narrowing to the `i64` of a UTC millisecond), and an overflow is `ClipError::DurationTooLarge`, never a wrap or a panic; the same for `media_offset_ms` and the sum of `duration_ticks`; `started_at_ms` is an `i64` (`UnixMs`), the `tfdt` difference is multiplied in `u128` (at most about 2.05e17 ms, which always fits an `i64`), and the wall time must land in `0..=i64::MAX`; the table test is in section 11), **`Wardenlens-Clip-Segment-Map`** (`<media_offset_ms>@<wall_ms>` per included segment, where `wall_ms` is the wall time of that segment's **first included fragment** (not the segment's start) and `media_offset_ms` is the rebased clip time of that fragment, rounded down; comma separated, at most 32 entries and 1 KiB, so the player can map the playhead to wall time and show the gaps between segments that the contiguous `tfdt` hides) and, when the
  clip is shorter than asked, `Wardenlens-Clip-Truncated: codec_change|open_segment|max_secs|max_segments|clock_step` (a cap cuts the
  **end**, never the start). Streamed with the download pump (idle 30 s, a **clip permit**, cap 4), `clip.max_bytes` (default **512
  MiB**, range 16 MiB-2 GiB; `413` before any byte), the 30 s credential recheck, and no `Range` in v1.
- **Alignment.** Whole fragments only. **Start:** the fragment containing `from`, or, if `from` falls in a **gap** between
  segments, the first fragment starting at or after it; if **both `from` and `to` fall in the same gap**, there is nothing to cut and the answer is `404`. A clip must start on a sync sample: if that fragment's first
  sample is not a sync sample (an early-flushed fragment, ADR 0005 section 2), the start moves forward to the first
  later fragment, in this or a later segment, whose first sample is sync; if none exists in the range the request fails
  (`ClipError::NoSyncStart`, `422`), never an undecodable clip. A `to` in the future is **clamped to now**. **End:** the fragment containing `to`, or for a `to` in a gap
  the **last fragment ending at or before `to`**. So a clip can begin up to one GOP (3.5 s per ADR 0002) before `from` and
  end up to one GOP after `to`, unless the start moved forward; the headers state what was cut.
- **Pure cutter in core, not in `wardenlens-mp4`.** The `api` crate depends on core ports only (ADR 0004 section 8); making
  it depend on `wardenlens-mp4` would add an edge that ADR would have to amend, and the cutter needs no writer: it needs
  the box walk that already lives in `core::mp4box` plus byte patches. So `core::clip::plan_clip(segments:
  &[SegmentFragments]) -> Result<ClipPlan, ClipError>` is pure (ARCH-1). Per segment, in time order, it takes the `avcC`
  bytes, the timescale, `started_at_ms`, and the fragment table `(offset, moof_len, total_len, tfdt, duration_ticks,
  first_sample_sync)`; it returns `Header { init_bytes_range, mvhd_offset, mehd_offset, total_ticks }` then
  `Copy { segment, offset, len, new_mfhd_seq, new_tfdt, expect }` entries. `expect` carries what the executor re-verifies.
  *As built (#306):* the signature is `plan_clip(segments, ClipRange { from_ms, to_ms }, &ClipLimits)` (the range is half-open,
  so a `to` exactly on a fragment boundary does not include the next fragment; the caps `clip.max_span_secs`, `clip.max_bytes`
  and `clip.max_fragments` come from `core::live::ClipLimits`); the header step is `{ segment, init_len, total_ticks }` because
  `patch_init_duration` finds the two fields itself; `core::clip::apply_plan` is the pure in-memory executor (reading files
  stays with the caller). `core::mp4box::fragment_table(source, stop_at_ticks)` also returns the `avcC` bytes, the timescale and
  the init length, and refuses a fragment whose `trun` sample data (data offset plus sample sizes) does not lie inside the
  `mdat` that follows its `moof` (`SampleDataOutsideMdat`; ADR 0005 section 9). **Rebase:** every fragment is re-based onto the
  end of the previous fragment of the clip (`new_tfdt` is 0, then previous `new_tfdt` + previous duration), so a hole in a
  source segment is dropped and the total duration is exactly the sum of the fragment durations. **Order:** the caller passes segments in `started_at_ms` order. Once the clip has started, each next segment gets an effective wall start: if its `started_at_ms` is not later than the previous included segment's it is `ClipError::OutOfOrder` (a segment listed twice, or in reverse order); at or after the previous fragment's end it keeps its own start (a gap is kept); up to `MAX_SEGMENT_OVERLAP_MS` (5 000 ms, a constant in `core::clip`) before that end it is placed at the end (jitter, clock drift and small clock steps abut, because a start is a first frame's arrival time and an end is camera-clock ticks); earlier still, the clip ends before the segment with `Wardenlens-Clip-Truncated: clock_step` (`Truncation::ClockStep`), reported when the range had not been reached. Selection, `Clip-End-Ms` and the segment map use the effective start, so `Clip-End-Ms >= Clip-Start-Ms` and the map's `wall_ms` is non-decreasing. A `tfdt` hole inside one source segment (foreign files only) is dropped by the re-base and shifts the media-to-wall mapping of the rest of that segment. `ClipError` adds
  `OutOfOrder`, `EmptyRange`, `SpanTooLong`, `NoFragments`, `NoSegments`, `TooLarge`, `MissingSegment` and `BadInit` (the init
  segment cannot be patched, carrying the box-walk error).
- **Rebase formula (superseded by the "As built (#306)" note under "Pure cutter in core" above: every fragment is re-based onto the end of the previous fragment of the clip; for gap-free segments the two agree).** For fragment `j` of included segment `s`:
  `new_tfdt_j = tfdt_j - tfdt(first included fragment of s) + sum of duration_ticks of all included fragments of earlier
  segments`, and `new_mfhd_seq` counts 1, 2, ... over the clip. A start in the middle of a segment therefore gets **`tfdt`
  0** on its first fragment, and consecutive fragments abut with no overlap and no gap (a wall-clock gap between segments
  is not represented; the headers carry wall time). Test: a clip that starts at the third fragment of a segment and spans
  into the next segment has contiguous `tfdt` starting at 0, checked against the sum of durations.
- **Header.** The first **included** segment's `ftyp`+`moov` bytes **as read from the file** (up to its first `moof`, at most
  `core::mp4box::MAX_PAYLOAD_LEN`), with `mvhd.duration` (32-bit) and `mehd.fragment_duration` (64-bit) overwritten by a
  pure `core::clip::patch_init_duration(&mut [u8], ticks)` that locates both fields with the box walk. (The mp4 crate's
  `InitSegment::duration_patch` only works on an init it built itself, so it is not reused; a total over `u32::MAX` ticks
  is `ClipError::DurationTooLarge`. The `mvhd` timescale must equal the 90 000 of the `mdhd`; the patch writes ticks in the `mvhd`
  timescale, so any other value is `ClipError::BadTimescale`.)
- **Fragment table.** `core::mp4box::summarize` returns only a duration and a frame count, so the table needs a new walk
  in `core::mp4box` (`fragment_table`): per `moof` its offset, `moof` length, `mdat` length, `tfdt`, summed `trun`
  durations and whether the first sample's flags mark a sync sample, with the same bounds as the adoption parser (ADR 0005
  section 9, `MAX_FRAGMENTS`) and **it stops at the first fragment that starts after `to`**, so a long segment is not walked past the
  clip. It skips `mdat` by offset, so a 60 s segment costs about 30 small reads.
- **Race safety.** Planning and copying use **the same open handle** per segment (opened through the `SegmentFiles` port,
  which survives a tier move, ADR 0005 section 8). At most **32** segments are opened for one clip; a range with more is **truncated** at the 32nd segment with `Wardenlens-Clip-Truncated: max_segments` (never an error).
  The executor re-verifies in the **bytes it read**: the `moof` fourcc and length, the `mdat` header and length, and the
  `tfdt` equal the plan's `expect`; a mismatch or a **short read aborts the response** (a truncated body; with a known
  `Content-Length` the client sees the failure), and it **never pads**.
- **Refusals (`ClipError`, one variant per cause, ERR-6).** A segment whose `avcC` or timescale differs from the first
  included segment's **ends the clip there** (`Wardenlens-Clip-Truncated: codec_change`; the clip never splices two codec
  configurations); `NoSyncStart`, a `tfdt` that goes backwards, a segment `core::mp4box` cannot walk, more than
  `MAX_FRAGMENTS`, `TooManyFragments` (a clip may include at most `clip.max_fragments`, default **20000**, range 1000-100000, about 300 s at 60 one-frame GOPs per second: `422`), `BadTimescale`, `DurationTooLarge`, `Changed` (re-verification failed) are errors.
- **Recap.** `GET /api/v1/cameras/{id}/recap[?kind=<EventKind>]` = a clip of the camera's **latest eligible closed event** (the `events` store of ADR 0007 section 8; any `EventKind` unless `kind` is given). **Eligible** is decided by **`EndReason::recap_eligible(self) -> bool`, a method in `wardenlens-core` next to ADR 0007's `EndReason`** (amended by #393; the api crate calls it and has no match of its own: **if `EndReason` is `non_exhaustive` (as `EventKind` is), every other crate must add a wildcard arm, but the defining crate need not**, so the exhaustive match can only live in core), an **exhaustive `match` with no wildcard arm**: `stopped`, `max_duration` and `source_lost` are eligible; `restart` (a shutdown or crash close) and `abandoned` are not, because their `ended_at` is not the end of the activity; a new end reason in ADR 0007 therefore fails the **core** build until it is classified, and a core table test over every variant pins the answer. `kind` is validated through `EventKind` with **no fallback**: an unknown value (`400 invalid_kind`), **a kind that has no event code (`client_disconnect`: `EventKind::event_code` returns `None`, ADR 0007 section 1; it is never an event kind) (`400 invalid_kind`, amended by #393; a table test over `EventKind::ALL` expects `400` exactly for the kinds whose `event_code` is `None`)**, a duplicate (`400 duplicate_param`), a value over 32 bytes or one containing a control character such as `%00` (`400 invalid_kind`), or any other query key (`400 unknown_param`) is refused; the clip is from from **2 s before the
  event's start** to the event's end, capped at `recap.max_secs` (default **30**, range 5-120; the cap cuts the end);
  `404 no_qualifying_event` if no eligible closed event ended within `recap.window_secs` (default **600**, range 60-3600) (an event that is merely not yet indexed is the `425` below). The 2x speed
  is a client `playbackRate`. A recap whose 2 s pre-roll falls in an **earlier segment with a different codec configuration**
  starts at the **event's own segment** (no pre-roll); `Wardenlens-Clip-Start-Ms` states the real start (the wall time of the first included fragment). **The open segment is not indexed** (ADR 0005 section 2: a row is inserted only after the
  file is closed), so a range that extends into it is served **up to the end of the last indexed segment** with
  `Wardenlens-Clip-Truncated: open_segment`, and the recap answers **`425 Too Early` with `Retry-After: 5`** when no indexed
  data covers the event's start yet. **Both only apply when the event (or the requested end) lies within the open-segment bound of now**: the open segment can
  hide data for at most the **arrival bound of ADR 0005 section 2 rule 3a (twice the configured hard maximum: 240 s with the
  defaults)**, which is what a stream whose media clock barely advances (a 1-tick RTP cadence) is cut by, not the media length; for an older range with no indexed data the answer is
  `404`, and the `open_segment` header is not set (the data is not in an open segment, it is missing). **Known limitation of v1:** a just-closed event is unavailable, or truncated, for up
  to that bound (240 s with the defaults). Proposed follow-up (below): read the completed fragments of the
  open `.part` file. The route reads ADR 0007's event store (`started_at`, `ended_at`, `end_reason`); this ADR fixes only
  how a recap maps onto the planner, and the clip route does not depend on it. The client fetches a recap once per event
  and loops it from a `Blob` (a 30 s clip of the highest-bitrate stream is about 32 MB).
- **`?download=1` and the UI.** A cookie-authenticated browser cannot navigate to a media URL (section 6), so the UI
  downloads with `fetch` into a `Blob`: **the browser holds the whole clip in memory, up to 512 MiB**, and the UI caps its
  own downloads at **512 MiB** (`clip.max_bytes` default). That cost is stated, not mitigated; a signed download ticket is
  not adopted.
- **As built (#308):** `crates/wardenlens-api/src/clips.rs`.
  - *Segments.* The index is read through the cursor until it has no more rows, bounded by 256 rows and 64 pages; if the bound is hit with rows left the clip is cut and says `max_segments`. Segments are opened in listing order and planned after each; the cap counts the segments the clip **uses** (a skipped segment does not count and its handle is closed at once). The **probe** is the first segment after the 32nd used one, opened to learn there is more: only the probe may fail to open silently (`max_segments`); any other segment that cannot be opened or walked fails the request with the recordings-download mapping (archive unavailable `503`, index unavailable `503` with `Retry-After`, not found `404`, I/O `500`), because the listing carries no codec identity and a guessed `codec_change` would be untrue. The tables read are bounded: more than `clip.max_fragments` entries before the segment just read is `422 too_many_fragments`.
  - *Refusals.* A fragment above 32 MiB (twice the recorder's 16 MiB early-flush bound) is `422 fragment_too_large` before any byte, so one fragment at most is buffered per response; a segment the box walk cannot read is `422 unprocessable_segment`; over `clip.max_bytes` is `413 clip_too_large`. `Wardenlens-Clip-Truncated: other` is sent for a truncation reason a later core version adds (the type is non-exhaustive); it is not in the closed list above and is not produced today.
  - *Recap.* The latest eligible event is searched in at most 5 pages of 100 events, newest first. A recap whose plan ends at or before the event's start (the event is in the open segment) is "no data": `425` inside the open-segment bound, else `404`; so is an event ahead of the API's clock. The re-plan from the event's own start (pre-roll in another codec) happens only when the codec change is at or before that start. `max_secs` is sent only when the cap really cut the plan; a plan that ends early for recent data says `open_segment`, for old data nothing.
  - *Limits (#395).* Clips and recaps share their admission and outflow with the recordings download (`crates/wardenlens-api/src/transfer.rs`): one slot of the per-connection media-stream budget (`503 connection_busy`, `Retry-After: 5`), then the per-principal cap of the **clip permit class** (`clip.max_concurrent_per_principal`, default 2: `429`, `Retry-After: 5`), then the class's global cap (`clip.max_concurrent`, default 4: `503`, `Retry-After: 5`). A clip no longer takes a download slot, so stalled clips never make `/recordings/{id}/file` answer `503`. The caps are the validated `LiveLimits` of the router's `LiveSettings` (one per-connection budget with live), with the ADR defaults (pinned equal to the `LiveLimits` defaults by a test) for a router without live settings; the serve configuration keys of the caps are #598's. The credential is re-validated every 30 s on a task of its own through the shared `revalidation::watch` (section 6): a definite revoke truncates the body, a third failed period aborts the connection (R9). A chunk the client does not take within the idle timeout aborts the connection and the slot is kept until it has ended. **The slot and the deadlines last as long as the body, not the pump:** after the last chunk is queued, after a revoke and after any other end of the pump, the class slot is kept until hyper drops the body, and the connection is aborted when that does not happen within the idle timeout (a reader that stopped, whose h2 stream window is at zero, is still bounded and still counts against the per-principal cap). **Slow-reader floor:** in every 30 s window the reader must take 256 KiB (or what is left, when less; about 8.5 KiB/s), else the connection is aborted; the time the producer spends reading does not count against the reader; the first window can be met by what hyper's buffers absorb, so a hold is cut within two windows. **Maximum duration (owner ruling 2026-12-05):** a transfer is cut (R9) when it has lasted 1 h, however well the reader keeps up (the key `api.max_transfer_secs`, default 3600, range 60-3600, so it only tightens; #598). Reason: a reader exactly at the floor would hold a slot for size over rate (a 512 MiB clip: about 17 hours); the duration bounds the hold time, and the worst case a principal can hold is its caps times 1 h (2 principals x caps x 1 h).
- **Range playback / export in the UI** uses the same route, so a timeline scrub is a new clip request. HLS over the
  recorded fMP4 is possible later and is not decided.
- **As built (#309):** the full-screen view (`crates/wardenlens-ui/src/recorded.rs`, pure parts in `timeline.rs`). *Playback.* One
  click is one clip request for **60 s** from the clicked time (`to` never after the page's now; the page asks for the next minute
  when one ends, and goes live when the last recording ends). The clip route needs the CSRF header and CSP allows `media-src blob:`
  only, so the page `fetch`es the answer (same origin, `redirect: error`) into a `Blob` and plays that through an object URL, with no
  `MediaSource`: the answer is a complete fMP4 with its `Content-Length`, a clip over 512 MiB is refused from the header before a
  byte is read, a `429` or `503` is asked again up to 3 times after its `Retry-After`, and the playhead is mapped to wall time
  through `Wardenlens-Clip-Segment-Map`. *Address.* `/live/<id>` is live and `/live/<id>?t=<UTC ms>` is recorded playback from
  `t` (exactly one canonical `t`, inside 2000-2099, else the live view); every change of it **replaces** the history entry, so the
  back button and Esc leave the view in one step. *Timeline.* The last hour of `/recordings` (pages of 1000, at most 5), segments
  closer than 5 s drawn as one span, as SVG rectangles whose positions are attributes (no inline style); the pixel-to-time mapping
  is `timeline::Axis` (monotonic, round trip within one pixel at 360 to 2560 px). The times shown are UTC. *Download* repeats the
  range last asked for with `download=1`, into a `Blob`, out through a link.
- **As built (#310):** the Archive page (`crates/wardenlens-ui/src/archive_view.rs`, pure parts in `day.rs`, `selection.rs` and
  `archive.rs`). *Day.* The calendar day is the **viewer's local day** in the browser's zone: `day::day_bounds` maps a calendar date
  and a zone (a function from a UTC instant to its offset, `Date.getTimezoneOffset` in the browser, a fixed table in the tests) to the
  UTC range `[from, to)`; a day starts at the last instant the local clock turns to midnight, so the days partition the timeline
  across a summer-time change (23 and 25 hour days, a half-hour change, a change at midnight) and a calendar day a zone skipped has no
  range. The listing is asked for exactly that range, and the timeline draws it (pages of 1000, at most 5, as the full-screen view;
  a day that needs more says so). *Tiers.* Segments are merged into spans **per tier**, so the archive's stretches are drawn in their
  own colour and listed with a badge. *Export.* A range is picked by dragging (or Shift and the arrow keys) on the timeline, kept inside
  the day, never after now, rounded to whole seconds and at most **300 s** (the server's default `clip.max_span_secs`; the server does
  not tell the page its setting, so a longer range is held back with a notice, and a server set lower answers `400 span_too_long`,
  which is its own notice). One click is one clip request for that range with `download=1`, the full-screen view's fetch, retry and
  size bounds, saved through a link. A `503` with **no `Retry-After`** to a range that reaches an archive-tier span is "the archive is
  unavailable": it is shown as such and **not asked again** (the busy and index-unavailable `503`s carry `Retry-After: 5` and are
  retried as before).
- **Amended by #597 (Archive follow-ups):** *Tier spans* are merged in start order and a segment of the other tier ends the run, so
  one tier's segments are never merged across the other's (archive, a short hot segment, archive is three spans). *Cut listings:* the recordings listing is in start order (`started_at`, then id), and segments may overlap by up to
  `MAX_SEGMENT_OVERLAP_MS`. When the page's listing was cut short (`partial`), a range that ends after the **start of the last segment
  read** counts as possibly archive for the `503` rule above, because every unread segment starts at or after that start and may overlap
  the range (the end of what was read is no bound); a cut listing with nothing read counts every range as possibly archive. *Stale clock:*
  the page reads `now` and today again on a pointer press on the timeline, on any key pressed on the timeline and when it gets focus
  (today is set only when the day changed). A new selection clears the export notice unless an export is in flight. The archive `503`
  is still told apart only by the missing `Retry-After`: this ADR defines no error `code` for it, so a proxy's bare `503` to a range
  that touches the archive is labelled the same (follow-up once the server names one).
- **Amended by #761 (the Archive page plays):** nothing on the Archive page played video; it now opens the **one** full-screen recorded
  player of the Live page (#309, `/live/<camera>?t=<UTC ms>`, `routes::playback_path`), not a second player. *Where.* A **click**
  (or tap) on the timeline at a recorded stretch of either tier plays from the time under the pointer (`archive_open::play_time`:
  within three drawing units of the day, `timeline::play_on`, so a minute drawn two units wide is hit; a click in a gap opens nothing and
  selects nothing). Each stretch of the list is a link (`a.archive-play`, `href` the player's address, `aria-label` `Play <camera> from
  <local time>`, at least 44 px high) that plays from the stretch's start; Tab reaches it and Enter follows it. The archive badge stays.
  *Click or drag.* `archive_open::gesture` judges the pointer by the pixels it moved between press and release. A **mouse** is a click
  while its widest movement, along the timeline or across it (the larger of the two), is **at most 2 px**; 3 px or more, however far, is
  a drag, which selects and never plays (one that went off the day or off the timeline's rows is a drag: the time under the pointer is
  clamped to the day, the pixels are not). A day is 700 to 2000 px wide, so a pixel is 40 to 125 s: a trackpad's one or two pixels of jitter
  on a click is still a click, and a drag of three pixels is a range of 2 to 6 minutes, held at the 300 s cap when longer (a range
  shorter than three pixels is picked with the keyboard). The coordinates are the whole-pixel `clientX`/`clientY` of the browser binding (the fractional form is behind an unstable
  web-sys flag), so a 2 px tolerance is exact to whole pixels. A press whose time under the pointer could not be read on a move is a
  drag. A **finger or pen** is a tap while it stays strictly inside **10 px** along the timeline (it cannot be steady to the pixel; a
  range longer than the cap is still held at the cap). The drag still selects by the selection's own rules (the 1 s minimum applies)
  and never plays; `pointercancel` (a touch the browser turned into a scroll) is neither and drops the half selection. The timeline sets `touch-action: pan-y` so a horizontal touch drag reaches the page's pointer events. *Coming back.*
  Opening leaves `archive_open::Return` (camera, day, scroll, the address opened and, since #789, the Archive address it was left from:
  it applies only there, ADR 0010 section 5) in the shell's `ArchiveMemory` (`app.rs`); the player, when it is at
  exactly that address, closes with a step back in the history (as for a tile) and the page, read once on its next mount, shows the same
  camera and day and scrolls to where it was after its first data has rendered. This is in-memory, not the address: a reload of the
  player's address, or a forward step to it after coming back, closes to the Live grid as any deep link does. A choice in the
  navigation (leaving the player by Recent, Archive or any section) forgets the memory, so a later visit starts at today; the browser's
  Back button is a step back like Close and restores it. *Stale stretches.* When the camera or the day changes the page draws, links
  and plays none of the old stretches until the new listing arrives (they are cleared at once), so a link or a click never pairs a
  camera with the stretches of another. The URL form of the page's
  state (`/archive/<camera>/<YYYY-MM-DD>`, #593) is still to do for the day and compatible with this: the day is read from the memory
  where #593 will read it from the address. The camera is in the address since #780 and #789 (ADR 0010 section 5).

### 11. Tests the implementing tasks must write

(Acceptance material, so the ADR's numbers are enforced.)

- **Transport matrix**: `{http h2, http loopback, ws} x {all, keyframes}` asserting the same init + fragment bytes from one
  hub; keyframes mode has its own `mfhd` sequence and a varying GOP follows the measured interval.
- **Hub**: (a) a **3.5 s GOP join test**: a subscriber joining at the end of a 3.5 s GOP receives the whole burst and is
  not marked lagged; (b) **a reader at 90 % of the media rate ends `lagged` after `10 x max(3 s, GOP) + live.lag_persist_secs` of wall time** (38 s for a 3.5 s GOP); a **5 s RTP step** (camera pause) lags nobody; the burst is read entry by entry, a reader that stops ends `lagged`, and a join burst that does not drain within 10 s ends `lagged`; memory never exceeds the section 7 formula `M <= H x (W + T) + S x P` (measured with a counting allocator, with every subscriber stalled holding a maximum frame to check `P`); (c) **retained bytes <= W after every push**: a stream with a **1-tick RTP cadence**, **all-intra frames at link rate**, and a 1 s-GOP 100 Mbit/s stream; the entry and age bounds; a current GOP over `W` ends only the all-frames cursors (`restarted`), **a keyframes subscriber stays connected across three oversize GOPs** with its own `mfhd`/`tfdt`, and three `restarted` within 60 s switches the player to keyframes mode; `W` and `tee_bytes` below their minima, and age <= `window_min_ms` + 3.5 s, are refused at config load; **a tee-dropped frame that carries `params`, followed by keyframes without params, gives a new epoch with the new init within one GOP** (the tee carries the params forward), **and the next delivered frame has `discontinuity` set**; **(d) a stall that ends the epoch and resumes without params builds the next epoch's init from the kept parameter sets**; a key view that does not fit is not built and never evicts the current GOP, and a keyframes joiner after an overrun waits at most one GOP; two maximum frames can be charged together; a B-slice hub answers `422 b_frames_unsupported`; the tee charges `len + 256`; the held-back frame keeps its permit until it is in the window; (e) **RTP loss**
  with unchanged parameters keeps every subscriber connected, drops to the next keyframe and the next fragment is a
  keyframe, the last pre-loss frame spans the gap (no `tfdt` jump) and the live clock is not reset; an SPS change, a 10 s stall, a B slice (sticky) end the epoch; the client backoff resets only after 10 s of
  media; (f) recording keeps writing and its frames are byte-identical with 300 stuck live subscribers and with the tee
  budget exhausted; the offer never waits, and the recorder path buffers the supervisor's channel capacity plus the one frame in hand, as without the tee (a ready burst is not dropped by the hop, which does not exist).
- **Player and transport fallbacks (both transports; moved out of Hub (c) by #393)**: three `lagged` ends within 5 minutes (and three `restarted` within 60 s) trigger the `sub` then keyframes fallbacks identically over HTTP (via `wlnd`) and over the WebSocket; an EOF without `wlnd` counts as `source_lost`; **a box-reader table**: an unknown box type within the bound is skipped and not passed to MSE, box size 0, size 1, sizes 2 and 7 (and a proptest or loop over every size 0-7), `MAX_SAMPLE_LEN + 4 KiB + 1` and a `wlnd` of another size or with a code outside 1-5 each end the stream as `source_lost`, and a trailing byte (or a trailing unknown box) after `wlnd` counts as `source_lost`; **`wlnd` is never appended to the `SourceBuffer`**; a WebSocket with no media for `live.idle_media_secs` receives `end` `source_lost` and then a `1000` close, and the player counts it as it counts HTTP's `wlnd` 3.
- **Caps**: at each limit and limit+1 for every class in section 7, per principal (`429`) and global (`503`), including
  remote per-principal; **the WebSocket permit is held by the upgraded task**: the `cap + 1`th socket is refused and
  closing one frees one slot; **a zero-window h2 peer that still acks pings has its whole connection closed within `write_timeout + 1 s` (the R9 abort through #344's handle), the permit is released and the pinned memory is freed (counting allocator, five `MAX_SAMPLE_LEN` slots); the same for a clip and a download; a client that closes (`RST_STREAM`) frees the permit within 1 s while the camera is stalled; HTTP live ends after 60 s without media;** a main hub with no source answers `503` after 8 s; a refused request (bad CSRF header, bad origin) never
  holds a permit (cap fully used, refusals still `403`, not `429`/`503`); revoking a token frees its slots within one
  recheck; the invariant validation rejects a sum over 128 and an event bound outside 1 to 64.
- **Cross-site (security)**: cookie + no `Origin` + no CSRF header on every cookie media route -> `403` with no permit
  taken; cookie + `Sec-Fetch-Site: same-site` and `cross-site` -> `403`; WS with no `Origin`, another host, another port,
  another scheme, `null`, two `Origin` headers -> no upgrade; a token in the query string is ignored (`401`); a bearer
  request without the CSRF header is accepted.
- **WebSocket limits**: any client text, binary or **continuation-fragmented** message (many 1-byte fragments that add up
  past 4 KiB, and one 4 KiB + 1 frame) closes `1008`/`1009` without buffering more than 4 KiB; one send at a time (a
  second fragment is not written before the first flush); `init`/`end` messages and close codes match section 5; the
  video socket never shares a cap with ADR 0007's event socket; shutdown closes `1001`; a stalled client is dropped without a close frame; no pong within 10 s closes `1001`; 60 s without media sends `end` `source_lost` and then closes `1000`; `crates/wardenlens-api/live-ws.schema.json` matches the Rust text-message types.
- **Classing (amended by #393 and #396)**: **the per-connection media-stream budget and live sub-cap** are tested on one h2 connection shared by several tabs: (1) **12 media streams** (10 live + a clip + a download), then an ordinary `GET` still completes; (2) the **11th live request gets `503 use_ws`** with `Retry-After: 5` and no permit taken while a clip or download still has its slots; **10 live tiles open, then a clip and a download both succeed**; **a request that the budget admits and the per-principal cap (`429`) or the global cap (`503`) then refuses gives its budget slot back**: the connection's counts are the same before and after the refusal, for live, clip and download (a leaked slot would shrink the connection's budget until it closes); (3) with the budget full (10 live + clip + download), a **third clip or download gets `503 connection_busy`** with `Retry-After: 5`, and the player **moves one HTTP tile to `wss` before each retry, and the clip succeeds within the 3-retry bound**; the test does not assert the first retry, because hyper may not have dropped the aborted body yet and a reconnecting HTTP tile may take the freed slot (section 4); with no live tile of this page to move (a **second tab** holds the live slots, or a proxy's other users) it moves nothing, waits `Retry-After` and reports the error after the third retry; a **two-tab case**: tab A holds 10 live tiles; tab B (its own page, no tiles) asks for a clip and a download on the shared connection, and **both succeed** (they are the 11th and 12th streams, as in (2)); B's **third** clip or download then gets `503 connection_busy`, B moves nothing, retries up to 3 times and reports the error; A's tiles are untouched throughout; (4) **abort one stream and reopen at the limit: the reopen stays on HTTP, or falls back to `wss`, or (at the per-principal cap) gets `429` and then retries with the section 1 backoff; it never surfaces an error** (it is a race with hyper's body drop, section 4), and the counter returns to its pre-reopen value once the aborted body is dropped; (5) **many concurrent requests (a barrier, live and non-live mixed) never admit more than 10 live or more than 12 in total** (one atomic word), including in a loom-free stress loop of at least 1000 rounds; (6) the guard is released when the response **body** is dropped, not when the handler returns (a request whose handler returned but whose body is still open keeps its slot); a config with a sub-cap above the budget minus 2 is refused at load naming both keys; `capabilities.limits` reports `media_streams_per_connection` 12 and `live_streams_per_connection` 10; `?kind=` tests (`%00`, an unknown value, a duplicate `kind`, a 33-byte value, another key: each `400` with its code; **a table over `EventKind::ALL`: `client_disconnect` and any kind without an event code is `400 invalid_kind`, every other kind is accepted**); a core table test over every `EndReason` variant for `recap_eligible` (the api test only checks that it calls it); a recap whose latest closed event is `restart` or `abandoned` skips it (and `no_qualifying_event` when none else); `to` in the future is clamped before the span check; the player opens at most the reported number of HTTP tiles (10) and moves the 11th to `wss`; `HEAD` on the media routes is `405` and takes no permit; the player aborts live fetches on `visibilitychange`/`freeze`; a table test of section 8 including a tailnet IPv4 address and a tailnet IPv6 address (inside `fc00::/7`, so the order matters) classed `Remote` by default (ADR 0015) and not `Local` through the ULA entry and a loopback request from `tailscale serve` classed through `api.trusted_proxies`, loopback peer + `X-Forwarded-For` -> `Remote`, untrusted peer + each
  forwarding header, multiple `X-Forwarded-For` lines joined in order, an all-trusted chain (leftmost), a malformed entry,
  `Forwarded` ignored for the address but `Remote`, IPv6 ULA and link-local `Local`, global IPv6 `Remote`, IPv4-mapped.
- **Query** (P4): `stream=main&stream=sub`, `mode=%00`, a 257-byte query -> `400`; a camera without a sub stream: default
  `main`, explicit `stream=sub` `404`; sub cold start over 8 s -> `503`.
- **Clips**: three segments with a codec change (clip ends there, header says so); a mid-segment start gives `tfdt` 0 and
  no overlap; `from`/`to` in a gap and **both in the same gap (`404`)**; more than 32 segments (truncated, `max_segments`); an early-flushed non-sync first fragment (start moves forward, or `NoSyncStart`); every
  `mdat` is byte-identical to the source; a file replaced or truncated between plan and copy aborts (`Changed`/short read,
  never padded); the header duration equals the summed ticks (`patch_init_duration` on read bytes); a recap into the open
  segment is truncated with the header and `425` when nothing is indexed **only if the event ended within the open-segment bound (240 s with the defaults)**, else `404`; the recheck runs in its own task with a 5 s timeout, ends a clip only on a definite revoke, and ends it after three consecutive verifier failures (ADR 0007 section 9); `to` in the future is clamped; a clip over `clip.max_fragments` is `422`; a non-90 000 `mvhd` timescale is `BadTimescale`; **a table test of the wall-time and offset arithmetic, one expected result per row, none panics or wraps**. A real segment start is a `UnixMs`, bounded to 2000-2099 (`UnixMs::MIN` to `UnixMs::MAX`, both public), so **with real data no term of the wall time overflows** (the largest sum is about 2.05e17 ms); the rows below test the **raw helper** (`core::clip::fragment_wall_ms`, over an `i64`), which also takes values no `UnixMs` can hold (amended by #396):

  | `started_at_ms` | `tfdt` difference (ticks) | expected |
  |---|---|---|
  | 0 | `u64::MAX` | `Ok` (about 2.05e17 ms) |
  | `i64::MAX` | 0 | `Ok` |
  | `i64::MAX` | 90 (1 ms) | `DurationTooLarge` |
  | `i64::MAX - 1` | 90 | `Ok` |
  | `i64::MAX - 1` | 180 | `DurationTooLarge` |
  | `i64::MAX - 1` | start 90, end 91 (rounded up to 2 ms) | start `Ok`, end `DurationTooLarge` |
  | `UnixMs::MAX` (`4_102_444_799_999`) | `u64::MAX` | `Ok` (the reachable worst case: about 2.05e17 ms) |
  | -1 | 0 | `DurationTooLarge` (negative wall time) |
  | -1 | 90 | `Ok` (0) |
  | `i64::MIN` | 0, 90, `u64::MAX` | `DurationTooLarge` |

  and for the tick sums: `total_ticks` = `u32::MAX` is `Ok`, `u32::MAX + 1` is `DurationTooLarge`; a sum of durations that overflows `u64` (`u64::MAX` + 1) is `DurationTooLarge`; `media_offset_ms` of `u64::MAX` ticks is `Ok`.
- **Browser test**: a headless-Chrome script (`scripts/tests/live-browser.test.sh`) serving synthetic video through the
  real hub over **TLS with h2** (self-signed test certificate, `--ignore-certificate-errors` for the test only) and over
  `wss`, asserting playback starts, p95 hub-to-glass latency under 1000 ms, **a stalled tile's connection is aborted within `live.write_timeout_secs` + 1 s plus (Chrome's advertised stream window divided by the bitrate), and its other tiles reconnect (R9)**, an idle h2 connection gets `GOAWAY` at 30 s and a slow-`HEADERS` connection is closed (#344), a loss gap is skipped and an epoch change
  recovers. It looks for `$WARDENLENS_CHROME`, then `google-chrome`, then `chromium`; with none found it prints `SKIP: no
  headless browser (set WARDENLENS_REQUIRE_BROWSER=1 to fail)` and exits 0, and it **fails** when
  `WARDENLENS_REQUIRE_BROWSER=1` or `CI=true`; the gate prints the skip in its summary.

## Consequences

- Easier: one hub feeds every transport and staging (a plain hyper client reads `GET .../live`, no WebSocket client there);
  cheap idle tiles from the main hub's keyframes with no sub session; clips and recaps are byte copies; every cap, window
  and timeout is a named number; a third transport (WebRTC) plugs in as another cursor reader.
- Harder: **two transports** to keep byte-identical; the accept loop changes to `serve_connection_with_upgrades` and a TLS
  listener that negotiates h2 (ADR 0004 sections 2 and 9; ALPN and the certificate are the login ADR's); the per-frame
  `moof` overhead; a player that owns a live-edge policy and uses `fetch` into MSE (ADR 0010 must say the same, and must
  not claim the permit is held for a WebSocket's life); a new crate; a new dependency.
- ADR 0004 section 9's "cookies are not used" and "no CORS headers" stay true for CORS; the CSRF header, `Origin`
  and `Sec-Fetch-Site` rules apply to the cookie-authenticated media routes.
- ADR 0004 section 9's "streamed bodies are #62's" gains a second owner: live streams and clips follow the same pump
  pattern; downloads gain the 30 s credential recheck.

## Dependencies

| item | decision | what the implementing task must do |
|---|---|---|
| WebSocket server | axum's `ws` feature. axum 0.8.9's `Cargo.toml` lists it as `["dep:hyper", "tokio", "dep:tokio-tungstenite", "dep:sha1", "dep:base64"]` with `tokio-tungstenite` `0.29.0`, **`sha1` `0.10`** and **`base64` `0.22.1`**. `Cargo.lock` has `sha1` 0.11.0 only (used by the onvif crate), so `ws` brings **a second `sha1` (0.10) and its `digest` 0.10 line** into the tree; `base64` 0.22.1 is already locked next to the workspace's 0.23.1. | record `cargo info` facts for `tokio-tungstenite`, `sha1` 0.10 and the new transitive crates (version, licence, owners, last release), run `cargo deny` (`bans` for duplicates must be reviewed, `licenses`, `sources`), add `ws` to axum's features with `default-features = false`, keep `tokio-tungstenite` features minimal (no TLS, no `connect`, no deflate). Not observed here (no network query). **Observed by #300 (2026-12-03, `cargo fetch` and `cargo info` after the owner's approval; `cargo info` prints no release dates):** adding `ws` to `wardenlens-api` put 11 new packages in `Cargo.lock`: `tokio-tungstenite` 0.29.0 (MIT; github.com/snapview/tokio-tungstenite; 0.30.0 exists), `tungstenite` 0.29.0 (MIT OR Apache-2.0; github.com/snapview/tungstenite-rs; 0.30.0 exists), `sha1` 0.10.7 (MIT OR Apache-2.0; github.com/RustCrypto/hashes; 0.11.0 is the one already locked), `data-encoding` 2.11.1 (MIT; github.com/ia0/data-encoding), `rand` 0.9.5, `rand_chacha` 0.9.0, `rand_core` 0.9.5 and `getrandom` 0.3.4 (each MIT OR Apache-2.0; github.com/rust-random), `r-efi` 5.3.0 (MIT OR Apache-2.0 OR LGPL-2.1-or-later; github.com/r-efi/r-efi; used only on UEFI targets) and, target-specific, `wasip2` 1.0.4 and `wit-bindgen` 0.57.1 (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT; github.com/bytecodealliance), which are not compiled on Linux. `digest` 0.10.7 and `base64` 0.22.1 were already locked; `sha1` 0.10.7 uses the `digest` 0.10 line. **Feature deviation:** axum 0.8.9 declares `tokio-tungstenite` with its default features (`connect`, `handshake`) and no way to turn them off from the `ws` feature, so `connect` is on (it adds `tokio/net`, `stream`, `handshake`); neither TLS nor `deflate` is enabled (`cargo tree -e features`: `tungstenite` has `connect`, `data-encoding`, `default`, `handshake`, `http`, `httparse`, `stream` only). `wardenlens-api` also names `tungstenite` 0.29.0 directly (`default-features = false`, no new package) to tell its capacity error (answered `1009`) from other read errors. |
| HTTP/2 | `hyper-util` `server-auto` already enables `http2`; `h2` 0.4.20 is in the tree | set the h2 parameters of section 4; no new crate. |
| TLS | in-process rustls, owned by the login ADR (rustls 0.23.46 is locked) | ALPN `h2`, `http/1.1`; this ADR adds no TLS dependency. |
| Hand-rolled RFC 6455 | rejected | framing, masking, close and fragmentation are a classic bug source. |
| `wardenlens-live` crate | new, no new external crate | core, mp4, tokio `sync`/`time`. |
| Browser player | **Rust/web-sys code inside the `wardenlens-ui` wasm** (cross-ADR ruling R8): MSE, `fetch` and `WebSocket` through `web-sys`; no separate hand-written JavaScript module and no JS bundling | the web-sys feature list is the player task's; the wasm toolchain and `wasm-bindgen` build are ADR 0010's. The Appendix A harness page and the browser e2e test page may be throwaway JS that **never ships**. |

## Open risks

1. **Permanent sub-stream session** per camera is not measured (ADR 0002 measured two clients, not a held one). The sub hub
   is on demand; the first task repeats the two-client check with a held sub session on each vendor.
2. **Safari and iPhone.** Safari's MSE differs (`ManagedMediaSource`; iPhone before 17.1 has no `MediaSource`), and a clip
   has no `Range`. Not tested; the Rust/web-sys player must feature-detect (`ManagedMediaSource` versus `MediaSource`) and, where MSE is missing, fall back to a keyframes still
   or a clip `Blob`. **Owning task:** the browser player task (Downstream tasks), which must also decide with ADR 0010
   whether iPhone is supported at all.
3. **Latency was measured on loopback with plain HTTP/1.1 and `ws`**, synthetic encoder, one client. TLS, h2 and the LAN
   path are the shipped path and are **not measured**; the browser test (section 11) measures them in CI. A congested
   link adds RTT and TCP head-of-line stalls; the write timeout and `lagged` are the protection.
4. **`mode=keyframes` playback** (clamped durations, gaps) was designed, not measured.
5. **Reverse proxies.** One that buffers streamed bodies breaks HTTP live (WebSocket is the answer; `Remote` is
   WebSocket-only). Without `api.trusted_proxies`, any proxied request still carries a forwarding header and is `Remote`;
   a proxy that strips the headers makes every client look local, so the remote pool does not apply (the total cap does).
   A `tailscale serve` request arrives from loopback and is classed through `api.trusted_proxies` per ADR 0015 (#371).
   **A trusted reverse proxy that speaks h2 to the listener** multiplexes the streams of **many users** onto one connection, so the
   per-connection media-stream budget and live sub-cap of section 4 become **cross-user**: one user's tiles can make another
   user's live request `use_ws` and their clip `connection_busy`. This is a stated limit, not a bug: the player's fallbacks
   (`wss`, bounded retry) still work, per-principal caps still apply, and an operator who needs the budget per user has the proxy
   speak h1 to the listener or opens a connection per user. An **R9 connection abort** (a stalled tile's write timeout, section 4) behind such a proxy also **ends every other user's streams** on that connection, not just the stalled user's. (Non-live requests can then fill all 12 slots, and in a **multi-tab** browser another tab's live tiles can hold the slots; in both cases
   the page has no live tile of its own to move, section 4.)
6. **The recap depends on ADR 0007's event store and its `end_reason` set** (`restart` and `abandoned` excluded); a new end reason there must be classified for the recap.
7. **Memory** is bounded by the section 7 formula `M <= H x (W + T) + S x P`, not small: `W` + `T` = 48 MiB per hub by default plus
   up to 40 MiB pinned per stalled live stream (`P_h2`, worst case, every viewer holding a maximum-size frame, freed within `write_timeout + 1 s` by the R9 abort). A high-bitrate
   long-GOP camera can need a larger `live.window_bytes`; capabilities report it and the player falls back to keyframes mode.
8. **A clip is up to one GOP longer on each side** (or starts later after a non-sync fragment); read the headers.
9. **The 30 s credential recheck** is a window in which a revoked token can still stream or download.
10. **Plan deviation:** the plan routes live video through `/api/v1/ws`; this ADR puts video on per-stream sockets and
    leaves pushes to ADR 0007. It also adds a second transport, as ruled.
11. **Just-closed events** are unavailable to recaps for up to the open-segment bound, **240 s with the defaults** (section 10).

## Owner actions

1. **Axum's `ws` feature: approved by the owner on 2026-11-29**, for the video socket of this ADR and the event socket of
   ADR 0007 (its Owner actions 1). It adds `tokio-tungstenite`, a second `sha1` 0.10 and the rest that #300 recorded
   (Dependencies). Nothing is open here.
2. **Confirm the browser-test gate policy**: skip visibly without Chrome locally, fail in CI and with
   `WARDENLENS_REQUIRE_BROWSER=1`. This host has Chrome 158; the CI image must provide one (GitHub-hosted Ubuntu runners
   preinstall it; not checked here).
3. **Confirm the deviations** in risk 10 and the HTTP/2 amendment to ADR 0004 section 2.
4. **The login ADR must own** the TLS listener (ALPN `h2`, `http/1.1`), the config-load refusal of a non-loopback bind
   without TLS, the CSRF header, and `api.allowed_origins`; this ADR consumes them.
5. **ADR 0015 (#371) owns the class of a tailnet peer** (default `Remote`) and the `api.trusted_proxies` entry for `tailscale
   serve`; WebRTC and any TURN/STUN use stay gated by the operating mode (#343, ADR 0014).
6. **#344 owns the connection-level bounds** (write stall 10 s, h2 idle 30 s, first-`HEADERS` deadline) and the extended
   stuck-connection test; the pre-authentication bound of section 4 is an ADR 0004 section 9 amendment the owner confirms.
7. The player is wasm code, so the wasm target and `wasm-bindgen` tooling it needs are **ADR 0010's owner action**; this ADR adds none of its own.

## Downstream tasks

(Proposed; numbers are assigned when the tickets are created. Each carries "Amended by ADR 0008".)

| task | what the ADR fixes for it |
|---|---|
| core: live ports, config, clip planner | `EndReason::recap_eligible` (section 10) and the checked clip arithmetic (`DurationTooLarge`); `LiveSource`/`LiveSubscription`/`SubSessionControl`, `Stream`, `Mode`, `ClientClass`, `LiveLimits`, every default and bound in sections 1, 4-8; the classifier (section 8); the cap-sum validation (<= 128, event bound 1-64); `core::clip` (`plan_clip`, `patch_init_duration`, `ClipError`) and `core::mp4box::fragment_table` |
| mp4: live sample fragmenter helper | section 2 (one `Fragment::write` per frame; keyframe-view fragment with its own `mfhd`) |
| live crate and tee | section 1: window as the only store (hard cap `W`, entry and age bounds), cursors, lag rules, epoch/loss rules, `len + 256` byte-budgeted tee, on-demand sub hub, every config key and range of sections 1, 7 and 10 |
| api: accept loop, TLS/h2 and HTTP live | `serve_connection_with_upgrades`, h2 parameters, `live` and capabilities routes, caps, pump, CSRF/Origin rules; **the per-connection media-stream budget and live sub-cap of section 4 (one atomic word, guard in the response body)**, which the clip, recap and download routes call through the same type |
| **ingest: restream source (#328)** | the staging restream source that reads a Wardenlens live endpoint **strips the final `wlnd` box** and reports its code (it never passes it to the parser), refuses the box sizes of section 4, and counts an EOF without `wlnd` as `source_lost`; amended by ADR 0008 |
| **api: downloads (`recordings::download_segment`)** | the task that owns every `download_segment` change this ADR needs: **the media-stream guard** (section 4), **the per-principal download cap** (section 7, `api.max_downloads_per_principal`) and **the 30 s credential recheck task** (section 6) (ticket #395) |
| api: video WebSocket | section 5 limits, permit in the `on_upgrade` task, close codes, recheck, `crates/wardenlens-api/live-ws.schema.json` and its test (R4) |
| api: clips and recap | section 10 (recap reads ADR 0007's event store; `HEAD` is `405`) |
| **follow-up: recap of the open segment** | read the completed fragments of the open `.part` file (or the hub window) so a just-closed event is available |
| browser test and player | the player is Rust/web-sys code in the `wardenlens-ui` wasm (R8): section 8 policy, the `connection_busy` move-a-tile-and-retry rule and the box-reader bounds (section 4), iPhone/Safari path (risk 2); the section 11 browser e2e (TLS + h2, `wss`) may use a throwaway JS test page that never ships |
| WebRTC transport (spike #341) | the cursor, the AU slice and the class-wide caps of sections 1 and 7 |

## Appendix A: measurement harness (inlined, synthetic data only)

Three files in one `mktemp -d` directory; `run.sh http|ws au|gop` runs one 14 s trial and removes its Chrome profile. The
ffmpeg and Chrome commands are in section 9.

`proto.py`:

```python
#!/usr/bin/env python3
"""Throwaway ADR 0008 latency prototype. Synthetic video (ffmpeg testsrc2), loopback only."""
import base64, hashlib, json, os, queue, socket, struct, subprocess, sys, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODE = sys.argv[1]          # http | ws
FRAG = sys.argv[2]          # au | gop
SECS = int(sys.argv[3])
PAGE = open(os.path.join(os.path.dirname(os.path.abspath(__file__)), 'page.html')).read()
flags = '+empty_moov+default_base_moof+' + ('frag_every_frame' if FRAG == 'au' else 'frag_keyframe')
cmd = ['ffmpeg','-loglevel','error','-re','-f','lavfi','-i','testsrc2=size=1280x720:rate=25',
       '-c:v','libx264','-preset','ultrafast','-tune','zerolatency','-bf','0','-g','50',
       '-profile:v','high','-pix_fmt','yuv420p','-video_track_timescale','90000',
       '-movflags',flags,'-f','mp4','pipe:1']

class Hub:
    def __init__(s):
        s.lock = threading.Lock(); s.init = None; s.gop = []; s.subs = []; s.arrivals = []
    def publish(s, frag, is_key, tfdt):
        now = time.time()*1000
        with s.lock:
            if is_key: s.gop = []
            s.gop.append(frag)
            s.arrivals.append((tfdt/90000.0, now))
            for q in s.subs: q.put(frag)
    def join(s):
        q = queue.Queue()
        with s.lock:
            s.subs.append(q)
            for f in s.gop: q.put(f)      # catch-up burst from the last IDR
            return s.init, q
hub = Hub()

def boxes(stream):
    while True:
        h = stream.read(8)
        if len(h) < 8: return
        size, typ = struct.unpack('>I4s', h)
        body = stream.read(size-8)
        yield typ, h+body

def pump():
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE)
    ini = b''; moof = None
    for typ, raw in boxes(p.stdout):
        if typ in (b'ftyp', b'moov'):
            ini += raw
            if typ == b'moov': hub.init = ini
        elif typ == b'moof': moof = raw
        elif typ == b'mdat' and moof:
            i = moof.find(b'tfdt')
            tfdt = struct.unpack('>Q', moof[i+8:i+16])[0] if moof[i+4] == 1 else struct.unpack('>I', moof[i+8:i+12])[0]
            nal = raw[8+4] & 0x1f          # IDR iff the first NAL type is 5
            hub.publish(moof+raw, nal == 5, tfdt); moof = None
threading.Thread(target=pump, daemon=True).start()

result = {}
done = threading.Event()
def ws_frame(op, payload):
    n = len(payload)
    if n < 126: h = struct.pack('>BB', 0x80|op, n)
    elif n < 65536: h = struct.pack('>BBH', 0x80|op, 126, n)
    else: h = struct.pack('>BBQ', 0x80|op, 127, n)
    return h + payload

class H(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def log_message(s, *a): pass
    def do_GET(s):
        if s.path == '/':
            b = PAGE.replace('%MODE%', MODE).replace('%FRAG%', FRAG).replace('%SECS%', str(SECS)).encode()
            s.send_response(200); s.send_header('Content-Type','text/html'); s.send_header('Content-Length',str(len(b))); s.end_headers(); s.wfile.write(b)
        elif s.path == '/arrivals':
            b = json.dumps(hub.arrivals).encode()
            s.send_response(200); s.send_header('Content-Type','application/json'); s.send_header('Content-Length',str(len(b))); s.end_headers(); s.wfile.write(b)
        elif s.path == '/live':
            while hub.init is None: time.sleep(0.01)
            init, q = hub.join()
            s.send_response(200); s.send_header('Content-Type','video/mp4; codecs="avc1.640020"'); s.send_header('Cache-Control','no-store'); s.send_header('Transfer-Encoding','chunked'); s.end_headers()
            def chunk(b): s.wfile.write(b'%x\r\n' % len(b) + b + b'\r\n'); s.wfile.flush()
            try:
                chunk(init)
                while True: chunk(q.get())
            except Exception: pass
        elif s.path == '/ws':
            key = s.headers['Sec-WebSocket-Key']
            acc = base64.b64encode(hashlib.sha1((key+'258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()).decode()
            s.send_response(101); s.send_header('Upgrade','websocket'); s.send_header('Connection','Upgrade'); s.send_header('Sec-WebSocket-Accept',acc); s.end_headers()
            s.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            while hub.init is None: time.sleep(0.01)
            init, q = hub.join()
            try:
                s.wfile.write(ws_frame(2, init)); s.wfile.flush()
                while True: s.wfile.write(ws_frame(2, q.get())); s.wfile.flush()
            except Exception: pass
    def do_POST(s):
        n = int(s.headers['Content-Length']); result.update(json.loads(s.rfile.read(n)))
        s.send_response(204); s.send_header('Content-Length','0'); s.end_headers(); done.set()

srv = ThreadingHTTPServer(('127.0.0.1', 0), H); srv.daemon_threads = True
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()
print(port, flush=True)
done.wait(SECS+30)
lat = sorted(result.get('lat', []))
def pct(p): return lat[min(len(lat)-1, int(len(lat)*p))] if lat else None
print(json.dumps({'mode':MODE,'frag':FRAG,'ttff_ms':result.get('ttff'),'n':len(lat),'p50':pct(.5),'p95':pct(.95),'max':lat[-1] if lat else None,'min':lat[0] if lat else None}), flush=True)
os._exit(0)
```

`page.html`:

```html
<!doctype html><meta charset=utf-8><video id=v muted autoplay playsinline width=640></video><script>
const FRAG='%FRAG%', MODE='%MODE%', SECS=%SECS%;
const v=document.getElementById('v'); const ms=new MediaSource(); v.src=URL.createObjectURL(ms);
const t0=performance.now(); let ttff=null; const lat=[]; const frames=[];
ms.addEventListener('sourceopen',async()=>{
  const mime='video/mp4; codecs="avc1.640020"'; const sb=ms.addSourceBuffer(mime); sb.mode='segments';
  const q=[]; let busy=false;
  const pump=()=>{ if(busy||!q.length||ms.readyState!=='open')return; busy=true; try{sb.appendBuffer(q.shift());}catch(e){busy=false;console.log(e)} };
  sb.addEventListener('updateend',()=>{busy=false; pump();});
  const push=(b)=>{ q.push(b); pump(); };
  if(MODE==='ws'){ const ws=new WebSocket('ws://'+location.host+'/ws'); ws.binaryType='arraybuffer'; ws.onmessage=e=>push(new Uint8Array(e.data)); }
  else { const r=await fetch('/live'); const rd=r.body.getReader(); let buf=new Uint8Array(0);
    for(;;){ const {value,done}=await rd.read(); if(done)break; const n=new Uint8Array(buf.length+value.length); n.set(buf); n.set(value,buf.length); buf=n;
      for(;;){ if(buf.length<8)break; const sz=new DataView(buf.buffer,buf.byteOffset).getUint32(0); if(buf.length<sz)break; const box=buf.slice(0,sz); buf=buf.slice(sz);
        pend.push(box); const t=String.fromCharCode(...box.slice(4,8)); if(t==='moov'||t==='mdat'){ push(cat(pend)); pend.length=0; } } } }
});
const pend=[]; const cat=(a)=>{const n=new Uint8Array(a.reduce((s,x)=>s+x.length,0));let o=0;for(const x of a){n.set(x,o);o+=x.length}return n};
// live-edge policy (section 8)
setInterval(()=>{ if(!v.buffered.length)return; const e=v.buffered.end(v.buffered.length-1); const s=v.buffered.start(0);
  if(v.currentTime<s||e-v.currentTime>1.0) v.currentTime=Math.max(s,e-0.15);
  v.playbackRate = (e-v.currentTime>0.4)?1.1:1.0; v.play().catch(()=>{}); },100);
const cb=(now,md)=>{ const shown=performance.timeOrigin+(md.expectedDisplayTime||now);
  if(ttff===null){ttff=performance.now()-t0;} frames.push([md.mediaTime,shown]); v.requestVideoFrameCallback(cb); };
v.requestVideoFrameCallback(cb);
setTimeout(async()=>{ const arr=await (await fetch('/arrivals')).json(); const m=new Map(arr.map(a=>[Math.round(a[0]*1000),a[1]]));
  for(const [mt,sh] of frames.slice(Math.floor(frames.length*0.3))){
    if(FRAG==='gop'){ lat.push(sh-(arr[0][1]-2000+mt*1000)); }   // start inferred from the first fragment (unusable)
    else { const a=m.get(Math.round(mt*1000)); if(a!==undefined) lat.push(sh-a); } }
  await fetch('/r',{method:'POST',body:JSON.stringify({ttff,lat})}); },SECS*1000);
</script>
```

`run.sh`:

```bash
#!/bin/bash
# usage: run.sh http|ws au|gop
P=$(dirname "$(readlink -f "$0")")
U=$(mktemp -d "$P/chrome.XXXXXX")
python3 -I "$P/proto.py" "$1" "$2" 14 > "$P/out.$1.$2.txt" &
SP=$!
for i in $(seq 50); do PORT=$(head -1 "$P/out.$1.$2.txt" 2>/dev/null); [ -n "$PORT" ] && break; sleep 0.1; done
timeout 40 google-chrome --headless=new --no-sandbox --disable-gpu --user-data-dir="$U" --no-first-run --disable-background-networking --disable-component-update --disable-sync --autoplay-policy=no-user-gesture-required "http://127.0.0.1:$PORT/" >/dev/null 2>&1 &
CP=$!
wait $SP; kill $CP 2>/dev/null; sleep 1; pkill -f "user-data-dir=$U" 2>/dev/null
rm -rf "$U"; sed -n 2p "$P/out.$1.$2.txt"
```

(The first three per-GOP runs used an earlier page that matched arrivals by fragment start only; the page above is the
later one that infers the stream start. Both are unusable for latency, as stated in section 9.)

## Appendix B: review history

Round 1 (PR #340): reviewer, security auditor and adversary all failed it, plus findings from the ADR 0007 r2 audit.
Round 2 changes, by finding:

| finding (source) | resolved in |
|---|---|
| HTTP/1.1 about 6 connections per host starves the UI (adversary, blocker) | Context ruling; section 4 (h2 over TLS, parameters); Options 1 |
| Owner ruling: TLS on every non-loopback HTTP listener; WebRTC deferred, not rejected | Context; sections 4, 8; Option 5; Owner actions 4 |
| Cross-site GETs carry no `Origin`; `Sec-Fetch-Site` not universal; same-site other-port page (security major, adversary major) | section 6 rules 1-3; section 11 cross-site tests |
| Permit/check order; refused requests hold no permit (security minor) | section 6 rule 4; section 7; section 11 |
| Origin comparison on (scheme, host, effective port); scheme missing (adversary) | section 6 rule 2 |
| Recheck read-only; recheck for clips and downloads (security, adversary) | section 6 credential lifetime |
| 24 MiB bound not enforced: tee and ring bounded by frame count (security, reviewer, adversary) | section 1 (window only store, byte-budgeted tee, cursors, `Bytes`); section 7 formula |
| Eviction could drop the GOP keyframe; oversize GOP (adversary) | section 1 window rule |
| Fragmented WS messages bypass the 4 KiB limit; write buffers (security, reviewer, adversary) | section 5 inbound/outbound limits; section 11 |
| Permit freed at the `101`; ADR 0010 repeats it (reviewer, adversary) | section 5 permit hand-off; Consequences; section 11 |
| Lag threshold below join backlog (adversary) | section 1 Join; section 7 slow clients; section 11 (3.5 s test) |
| RTP loss ends every viewer's epoch (adversary) | section 1 epoch vs loss, backoff reset rule |
| Clip `tfdt` formula wrong (reviewer, adversary) | section 10 rebase formula and test |
| `from`/`to` in a gap; non-sync start after an early flush (reviewer, adversary) | section 10 alignment, `NoSyncStart` |
| Plan and copy race; short read; `max_ms` undefined (security) | section 10 race safety; `max_ms` dropped |
| Recap of the open segment (adversary major) | section 10 recap (`425`, truncation header, limitation); follow-up task |
| Forwarding headers, same-host proxy, IPv6 LAN, multiple XFF, all-trusted chain (reviewer, adversary) | section 8 |
| Remote pool global only (adversary) | section 7 table (remote per principal) |
| `sha1` 0.10 / `base64` 0.22.1, duplicate (ADR 0007 r2 audit, reviewer) | Dependencies; Owner actions 1 |
| Per-principal key mismatch with ADR 0007; 429 vs 503; 1003 vs 1008; event bound; `allowed_origins` owner (siblings) | sections 5, 6, 7 |
| Event socket carries no camera-health or storage messages (ADR 0007 r2 audit) | section 4 (REST camera state) |
| Tee forwarder must await the recorder send (reviewer, adversary) | section 1 tee |
| #412 r2: the forwarder hop dropped recorder frames on a ready burst and doubled the recorder buffer (reviewer, adversary); the tee is now offered on the recorder's thread (`TeedSource`, non-waiting `try_acquire` and `try_send`) and the recorder channel is the supervisor's own; `wardenlens-live` gains tokio's `rt` feature for `spawn_producer` (pump and `run_ticks` tasks) | section 1 tee; section 7 `T`; section 11(f) |
| Keyframes mode: own bytes and `mfhd`, varying GOP, B-slice stickiness (reviewer, adversary) | sections 1, 3 |
| api to mp4 edge vs ADR 0004 section 8 (adversary) | section 10: planner in core; header amendment |
| `LiveSubscription` associated type; sub-stream start port; `summarize` gap; `duration_patch` on read bytes (reviewer, adversary) | section 1 ports; section 10 header and fragment table |
| Capabilities `limits`, sub cold-start timeout, no-sub fallback, drop `1002` (adversary) | sections 8, 1, 4, 5 |
| iPhone/Safari path; ADR 0010 reconciliation (adversary) | section 6 rule 1 (fetch into MSE); risk 2 with owning task |
| No site count in the memory bound (reviewer) | section 7 formula in `H` and `S` |
| Inline the harness; correct the run count (reviewer) | section 9; Appendix A |

Round 2 (PR #340, head dc3512c): all three verifiers failed again, and the owner added the Tailscale ruling. Round 3
changes, by finding:

| finding (source) | resolved in |
|---|---|
| The 24 MiB window cap is soft: the 3 s floor and camera-controlled media time win; all-intra and 1-tick cadences (security, reviewer, adversary majors) | section 1 window rule (hard cap `W`, checked before every push, entry and age bounds, 3 s is a target not a floor); section 11 tests |
| A stale live stream is never marked lagged (reviewer, adversary majors) | section 1 join and lag (media-time trail bound, 10 s burst bound, 90 % reader test); section 7 |
| Memory formula misses pinned evicted fragments; `B_ws` vs `max_write_buffer_size`; held-back frame permit; tee overhead (reviewer, security) | section 7 formula with named terms and `P`; section 1 tee (`len + 256`, held-back frame); section 5 write buffer |
| h2 flow-control windows backwards; backpressure restated (security, reviewer, adversary) | section 4 (64 KiB / 256 KiB receive windows, outbound backpressure terms); browser test |
| h2 drops ADR 0004's idle and slow-header bounds; `timer`; pre-auth stream bound (reviewer, security) | section 4 (#344 R3, `http2().timer`, 16 streams, 64 MiB pre-auth bound, 10 s slot wait); section 11 stuck-connection tests |
| HTTP live permit has two owners; RST_STREAM while the camera is stalled; main hub without source (adversary) | section 4 (pump owns the permit, `Sender::closed()`), section 1 (503 after 8 s) |
| Loss text: the last frame spans the gap; live clock never resets, differs from the recorder; define oversize frame; supervisor contract (reviewer, adversary) | section 1 epoch and loss, tee |
| Capabilities recommendation vs the 6-connection limit; false WebSocket sentence; remote per-principal sentence (adversary) | sections 4 and 8 |
| Clips: more than 32 segments, `max_span`, same-gap `from`/`to`, `?download=1`, recap 425 vs 404 (reviewer, adversary) | section 10 |
| Shared plumbing: 1001 on shutdown, no close frame after a write stall, ping/pong, idle video socket, Retry-After, order (adversary) | sections 5, 7 |
| Origin rule must follow ADR 0009 (security, cross-ADR R1) | section 6 rule 2; R2 in rule 1; R4 schema file in section 5; R5 noted |
| Config keys and ranges; `SubSessionControl` error type; `LiveSubscription::init` returns the MIME (reviewer) | sections 1 and 7 |
| Owner ruling: Tailscale is the default remote path and allowed in every mode; WebRTC and TURN gated by the operating mode | Context, Option 5, section 8, Owner actions 5 |

Post-round-3 amendment (cross-ADR rulings updated 2026-11-29):

| ruling | resolved in |
|---|---|
| R4/R5: the video socket schema lives at `crates/wardenlens-api/live-ws.schema.json`, not under `docs/` | section 5, Downstream tasks, section 11 |
| R8: the player is Rust/web-sys inside the `wardenlens-ui` wasm; the e2e page is a throwaway that never ships | Dependencies row, risk 2, Downstream tasks, Owner actions 7, Constraints |
| R6: cookie `Secure` and HSTS keyed on the browser-facing origin scheme, owned by ADR 0009 | section 6 |

Round 3 (PR #340, head f42afc6): security passed with minors, the reviewer and adversary blocked. Round 4 changes:

| finding (source) | resolved in |
|---|---|
| hyper stops polling a body while it waits for h2 capacity, so a stalled stream outlives the pump and pins memory; also clips and downloads (reviewer, adversary majors; ruling R9) | section 4 (R9 connection abort through #344's handle, cost stated); section 7; section 11 |
| `P_h2` is five slots, `P_h1` missing; totals (reviewer, adversary majors) | section 7 (named slots, `P_h1`, M restated, 1.25 GiB at S = 32) |
| The keyframes fallback is defeated by the epoch end on a GOP overrun; `key_view` slot, own seq space and cursor; minimum W (reviewer, adversary majors) | section 1 (two deques, overrun ends only all-frames cursors, W >= 17 MiB); section 3; section 11 |
| A parameter change is lost when the tee drops its frame (adversary major) | section 1 loss rule |
| Tailnet IPv6 falls inside `fc00::/7` (adversary major, security minor) | section 8 (tailnet first, prefix by reference); section 11 |
| The credential recheck must follow ADR 0007 section 9 (adversary major, reviewer minor) | section 6 |
| Stale section 5 permit sentence (reviewer, adversary, security) | section 5 |
| Pre-auth bound must include request bodies (security, reviewer, adversary) | section 4 (128 MiB) and ADR 0004 line |
| Lag rule (b) after a camera pause; trail definition; 90 % reader text (security, reviewer, adversary) | section 1 join and lag (persistence, `head.tfdt - (cursor.tfdt + duration)`, 5 s RTP step test) |
| Tee freeze: minimum T, held-back release, the clone's charge (adversary) | section 1 tee (T >= 18 MiB) |
| HTTP live idle-media bound; first-HEADERS value; `max_concurrent_streams` vs the per-principal cap (adversary) | section 4 |
| `transport_not_allowed` in the check order (adversary) | section 6 rule 4 |
| Config coherence (age vs window_min and stall) (reviewer) | section 1 |
| Clips: fragment cap and walk to `to`; `to` in the future; `mvhd` timescale; 425/404 keyed to the arrival bound; recap pre-roll across a codec change (security, reviewer, adversary) | section 10 |
| B-slice sticky hub answers `422` with a fixed code (adversary) | section 1 |

Round 4 (PR #340, head a5bc8f3): security passed with minors, the reviewer and adversary blocked on the same two majors.
Round 5 (final) changes:

| finding (source) | resolved in |
|---|---|
| A parameter change is lost when the tee drops its frame; "the next keyframe that brings params" never comes because ingest sends params once (reviewer, adversary majors; controller error in the r3 ruling) | section 1 tee (params carried forward, charged outside the budget) and loss rule; section 11(c) test |
| h2 stream starvation: 16 streams equal the per-principal live cap (reviewer, adversary majors) | section 4 (per-connection live cap 12, `503 use_ws`, reserve of 4); section 6 rule 4; capabilities `live_streams_per_connection`; section 11 test |
| Key view precedence: a key view that does not fit is not built, built once per keyframe, a joiner waits up to one GOP (security, reviewer, adversary) | section 1 |
| Min W and min T are 18 MiB, above the formulas (reviewer) | section 1, section 7 |
| `LiveError::BFramesUnsupported`; `Lagged` is an end reason, not a subscribe error (reviewer) | section 1 ports |
| Section 7 cites section 6 rule 4 for the check order (security, reviewer) | section 7 |
| Permit released only when #344's handle reports the connection ended (security) | section 4 |
| ADR 0004 line 6 wording (reviewer) | ADR 0004 back-reference |
| Player rules: abort the fetch, hidden/frozen, per-connection tile limit, lagged fallback to `sub` then keyframes (security, reviewer, adversary) | section 8 |
| `HEAD` on media routes is `405` (adversary) | section 4 |
| Tee charge before the clone (adversary) | section 1 tee |
| Lagged close on the video WebSocket is `1013` after an end message (adversary) | section 5 |
| Stale text after ADR 0007 merged; the recap names its end reasons and excludes `restart` and `abandoned` (adversary) | header, section 10, risk 6, tasks |
| The clip header comes from the first included segment; a segment map for gaps (adversary) | section 10 |

Round 5 (PR #340, head 18a92d3): security passed with minors, the reviewer and adversary blocked. The owner authorised one
extra round. Round 6 changes:

| finding (source) | resolved in |
|---|---|
| `api.h2_max_concurrent_streams` has no range; the pre-auth bound and the per-connection cap depend on it (reviewer, adversary majors; security minor) | section 4: fixed at 16, key removed, range of `live.max_streams_per_connection` stays 1-12 |
| The HTTP player cannot learn the end reason, so the fallback rules never fire on the LAN (adversary major) | section 4 (final `wlnd` box, EOF without it is `source_lost`, unknown boxes end the stream); section 5 code table; section 11 tests on both transports |
| Params survive every epoch end except a param change (adversary) | section 1 epoch end; section 11(d) |
| The tee sets `discontinuity` on the next delivered frame (reviewer) | section 1 tee; section 11(c) |
| The stream reserve counts clips and downloads; `connection_busy`; counter released on drop or abort; atomic (reviewer, adversary, security) | section 4; section 11 |
| `?kind=` validation through `EventKind` with 400 codes; exhaustive match over the event `EndReason`; "latest eligible closed event"; `no_qualifying_event` (security, adversary, reviewer) | section 10 recap; section 11 |
| Risk 11 says 240 s (reviewer) | risk 11 |
| Segment map and `Clip-Start-Ms` use the first included fragment; ms rounding stated (reviewer, adversary) | section 10 |
| Clamp `to` before the span check (adversary) | section 10 |
| The per-principal download cap did not exist (adversary) | section 7 table (`api.max_downloads_per_principal`, 4) |
| `Retry-After` on `use_ws` (adversary) | section 4 |


Amendment #393 (after merge at the review cap, owner override "one extra round and then merge"; round 6 verdicts: adversary
BROKEN, security PASS, reviewer PASS). This changes no decision of the ADR; it fixes the one remaining defect and folds in the
round-5 and round-6 minors. Every item and where it landed:

| item (source) | resolved in |
|---|---|
| **Defect:** the shared 12-slot budget blocks clips, recaps and downloads when the live grid is full (adversary) | section 4: live sub-cap 10 inside the media-stream budget 12 (one atomic word, two checks), 2 slots always left; 4-stream reserve unchanged; `connection_busy` moves one HTTP tile to `wss` and retries (bounded); section 7 table row; section 8 player rules; section 11 Classing (10 live tiles then a clip and a download succeed; full budget, freed slot, retried clip succeeds) |
| Both numbers in `capabilities.limits` (ruling) | section 4 Capabilities, section 8 JSON (`media_streams_per_connection` 12, `live_streams_per_connection` 10) |
| Guard placement: in the response body, released on body drop (security, reviewer) | section 4 "Where the guard lives" |
| hyper drops a reset stream's body only when polled: the reopen can only race (all three) | section 4 "Abort and reopen is a race"; section 11 Classing (4) asserts stays on HTTP or falls back, never errors |
| `EndReason::recap_eligible` in core next to the `non_exhaustive` `EndReason` (reviewer) | section 10 Recap; section 11; Downstream tasks (core) |
| `?kind=` for a kind with no event code (`client_disconnect`) is `400 invalid_kind`, with a table test (security, reviewer) | section 10 Recap; section 11 |
| Stale wording: rule 4 and section 7 say "per-connection media-stream budget (`use_ws` / `connection_busy`)"; `live.max_streams_per_connection` and `live_streams_per_connection` renamed or documented (security, reviewer) | section 6 rule 4; section 7; section 4 (renamed to `live.max_media_streams_per_connection` and `live.max_live_streams_per_connection`; the capabilities key `live_streams_per_connection` keeps its name and now means the sub-cap) |
| A trusted reverse proxy speaking h2 makes the budget cross-user (adversary) | risk 5 |
| Unknown boxes: skipped up to a bound; size 0, size 1 and sizes above `MAX_SAMPLE_LEN` + overhead refused; EOF expected after `wlnd`, trailing bytes are `source_lost` (security, reviewer) | section 4 "Unknown boxes and bounds"; section 11 box-reader table |
| Wall time and `media_offset` use checked arithmetic mapped to `DurationTooLarge`, table test at `u64::MAX` (security) | section 10 Route; section 11 Clips |
| WS idle end sends `end` `source_lost`, then `1000` (reviewer) | section 5 keep-alive and close codes; section 11 |
| Duplicate "(d)" relabelled; transport fallback tests moved out of Hub (c) (reviewer) | section 11 (Hub (a)-(f); new "Player and transport fallbacks" bullet) |
| Task ownership: staging strips `wlnd`; one task owns the `download_segment` changes (guard, per-principal cap, recheck) (reviewer) | Downstream tasks ("ingest: restream source (#328)" strips `wlnd`; "api: downloads" (#395) owns the three `download_segment` changes); section 6 (r2 corrected the owner of `wlnd` stripping) |
| Round-5 security minor: atomic counter | already applied in round 6; kept and strengthened (one atomic word, concurrent test) in section 4 and section 11 |
| Other round-5 and round-6 minors not yet applied | checked against the findings of rounds 4 to 6: `h2_max_concurrent_streams` fixed, `Retry-After` on `use_ws`, clamp of `to`, segment map first fragment, risk 11 at 240 s, `discontinuity`, `no_qualifying_event`, `HEAD` 405 and the `wlnd` box are all present in the text; none was found outstanding |

Amendment #393, round 2 (PR #394, head ae783a7: security PASS, adversary SURVIVED, reviewer BLOCK with 4 majors):

| finding (source) | resolved in |
|---|---|
| **Major:** section 11 still said a WS idle close is `1001` (reviewer, security) | section 11 WebSocket limits: `end` `source_lost`, then `1000` |
| **Major:** "move a tile of that connection" is wrong across tabs (reviewer, security) | section 4 Player behaviour: one of this page's tiles; a page with none waits out `Retry-After` within the 3-retry bound; both causes (another tab, a proxy); section 11 Classing (3) two-tab case; `BroadcastChannel` coordination named as an optional follow-up |
| **Major:** box sizes 2 to 7 were unbounded (reviewer, security) | section 4 (every size below 8 refused); section 11 reader table (sizes 2 and 7, a loop over 0-7) |
| **Major:** `wlnd` stripping was assigned to the downloads row (reviewer) | Downstream tasks: new "ingest: restream source (#328)" row; the downloads row no longer mentions it; the round-1 row above corrected |
| Reopen at the per-principal cap: `429` then the section 1 backoff; the body holds the guard, not a permit (adversary) | section 4 abort-and-reopen race; "The body holds no permit" bullet |
| Arithmetic table: `Ok` or `DurationTooLarge` per row, `started_at_ms` is `i64`, `i64::MIN` (adversary) | section 10 Route; section 11 Clips table |
| Sub-cap default `min(10, budget - 2)` (adversary) | section 4 |
| Nested bold in rule 4 (reviewer) | section 6 rule 4 |
| Retry wording: after each `connection_busy`, up to 3 retries per request, player and UI API client (reviewer) | section 4 Player behaviour |
| Hedge "if `EndReason` is `non_exhaustive` (as `EventKind` is)" (reviewer) | section 10 Recap |
| HTTP idle media end is `wlnd` 3 then EOF (reviewer) | section 4 Idle media |
| Risk 5: an R9 abort behind an h2 proxy ends other users' streams (security) | risk 5 |
| The downloads task needs its own ticket (reviewer) | Downstream tasks, downloads row (#395) |

Amendment #393, round 3 (PR #394, head fb0851d: security PASS; reviewer BLOCK and adversary BROKEN on the same major):

| finding (source) | resolved in |
|---|---|
| **Major:** the two-tab case expected `connection_busy` for B's clip and download, which are the 11th and 12th streams and succeed per Classing (2) (reviewer, adversary) | section 11 Classing (3): both succeed, B's third request gets `connection_busy`, B moves nothing, 3 retries then the error, A's tiles untouched |
| Punctuation in Classing (3) (reviewer) | section 11 Classing (3) |
| Name #395 in the downloads row and in Appendix B (reviewer, adversary) | Downstream tasks, downloads row; in this appendix the row "Task ownership" (amendment #393, first table) and the row "The downloads task needs its own ticket" (round 2) |
| "one of this page's HTTP tiles (if any)" in the capabilities player rules (reviewer) | section 8 |
| Arithmetic row `i64::MAX - 1` with 91 ticks: start `Ok`, end `DurationTooLarge` (reviewer) | section 11 Clips table |
| Permit wording: "whose permit the pump releases once the dropped body closes its channel" (reviewer) | section 4 abort and reopen race |
| `started_at_ms` is `UnixMs` (2000-2099): the table tests a pure `i64` helper; reachable row `MAX_WALL_CLOCK_MS` + `u64::MAX` ticks is `Ok` (adversary) | section 11 Clips table and its premise |
| Classing (4): "or `429` then backoff" (adversary) | section 11 Classing (4) |
| Risk 5: the multi-tab case (adversary) | risk 5 |

Amended 2026-12-06 (task #304, round 2): `max_write_buffer_size` and `B_ws` are `MAX_SAMPLE_LEN` + 8 KiB and `P_ws` is 2 x
`MAX_SAMPLE_LEN` + 8 KiB, because the library refuses a maximum message at `MAX_SAMPLE_LEN` + 4 KiB (section 5, section 7).

Amendment #396 (minors left after #393; no decision of the ADR changes):

| item | resolved in |
|---|---|
| #395 named by the rows that Appendix B points to | the round-2 and round-3 tables of #393 above |
| Clips premise and `UnixMs::MAX` in the arithmetic table | section 11 Clips |
| Retried clip succeeds within the bound, not on the first retry; a refused request gives its budget slot back | section 11 Classing (3) and (2) |
| Endless unknown boxes: no bound, with the reason | section 4 "Unknown boxes and bounds" |
| Form-A lookups use the 16 permits of ADR 0007 section 9; the process-wide bound is 16 (the ticket's 16 + 128 = 144 was replaced by #490) | section 6 "Credential lookups" |
| Default of `api.event_ws_per_principal` | section 7 table |
| axum `ws` approved on 2026-11-29 | Owner actions 1 |
