# 0008. Live video, clips and the live-video WebSocket

- Status: proposed
- Date: 2026-11-29 (revised round 2, same day)
- Ticket: #274 (epic #17)
- Amends: ADR 0004 section 2 (HTTP/2 is now negotiated on the TLS listener), section 8 (a new `wardenlens-live` crate; the
  clip planner goes into core, so the api crate gains no new dependency edge), section 9 (accept loop,
  connection budget, streamed bodies, `Origin`), and ADR 0002 "Consequences" (per-camera connection budget). Builds on
  ADR 0005 sections 2, 3 and 9 (segment layout, adoption parser). The login model (sessions, CSRF header, TLS
  configuration, `api.allowed_origins`) is the login ADR (planned as ADR 0009, not yet written), referred to as
  "the login ADR". ADR 0007 (#273, round 3 is authoritative where it is cited) owns the event WebSocket.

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
> (2026-11-29) HTTP only with TLS: no plain unprotected HTTP connection on anything that leaves localhost. Clarified:
> this applies to the **HTTP listener** (API, UI, HTTP live streaming, WebSocket upgrades). WebRTC is not removed.

So: **both transports are built**; they read the same hub, go through the same auth layer (SEC-10) and have the same
caps. Every non-loopback HTTP listener is TLS (in-process rustls, configured by the login ADR); plain HTTP exists on
loopback only. LAN clients use **HTTP/2 over TLS** for HTTP live streaming (ALPN `h2`); internet clients use fMP4 over
`wss`; a plain-HTTP loopback client (development, tools) may use HTTP live with the same caps. **Consequence for ADR
0004:** its "plain HTTP, no TLS in v1" decision and the "bind refuses anything that is not private" rule are amended by
the login ADR; a non-loopback bind without TLS is refused at config load (owned by the login ADR's task, not here).

Constraints: no decode or re-encode on any path; recording must never be slowed by a viewer; every limit bounded
(SEC-2/3); no secret in a URL; `unsafe` forbidden; the host has Chrome 158 for tests but no wasm toolchain.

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
   is an open list. Nothing else here assumes only two transports.
6. **One multiplexed WebSocket carrying JSON push and all video** (the plan's single socket). Rejected: head-of-line
   blocking, one backpressure domain, a custom multiplex framing, per-stream caps become impossible to state. Video gets
   one socket per stream (section 5); the event socket stays ADR 0007's. **This refines the plan line "Live video goes as
   fMP4 over WebSocket" and the owner should see it.**

## Decision

### 1. Pipeline: one hub per stream, transport-neutral subscribers

```
ingest Frame --(await send)--> recorder (unchanged)
      \--(byte-budgeted try-send)--> LiveHub(camera, stream) --cursor--> HTTP/2 body | HTTP/1.1 body (loopback)
                                                              \-cursor--> WebSocket binary messages (wss)
                                                              \-cursor--> WebRTC (later, #341)
```

- **Crate and ports.** A new adapter crate `wardenlens-live` (depends on core, mp4 and tokio `sync`/`time` only; no
  dependency on recorder, ingest or api). Core gets, all generic (ADR 0004 convention, never `dyn`):
  `trait LiveSource { type Subscription: LiveSubscription; fn subscribe(&self, &CameraId, Stream, Mode) -> impl Future<Output = Result<Self::Subscription, LiveError>> + Send; }`,
  `trait LiveSubscription { fn init(&self) -> &Bytes /* MSE mime + ftyp+moov */; fn next(&mut self) -> impl Future<Output = LiveItem> + Send; }`
  with `LiveItem::{Fragment(LiveFragment), End(EndReason)}`, and a port for the on-demand sub session,
  `trait SubSessionControl { fn acquire(&self, &CameraId) -> impl Future<Output = Result<SubLease, _>> + Send; }` (the lease
  releases on drop; the cli implements it over the ingest supervisor). Pure types: `Stream { Main, Sub }`, `Mode { All,
  Keyframes }`, `ClientClass { Local, Remote }`, `LiveLimits`, `EndReason`.
- **Tee that cannot hurt recording and cannot grow without bound.** The cli forwarder **awaits** the send to the
  recorder channel (the supervisor contract: no frame is dropped before the recorder has it), then offers the frame to
  the hub with a **byte budget** `live.tee_bytes` = **16 MiB** per hub: a `tokio::sync::Semaphore` whose permits are bytes
  (`try_acquire_many(frame.len())`) travels with the frame and is released when the hub has consumed it. If the budget
  is exhausted the frame is dropped and counted as a loss (point "Loss" below). The hub never awaits the recorder, the
  recorder never awaits the hub. The extra copy of the frame is a memcpy (about 1 MB/s for the highest-bitrate main
  stream in ADR 0005).
- **The retained window is the only store of fragment data.** There is no `broadcast` channel carrying fragments. The hub
  holds `VecDeque<Entry>` under a mutex plus a `watch` of the newest `seq`; `Entry = { seq, tfdt, is_sync, bytes: Bytes,
  au_offset }` where `bytes` is the complete live fragment (`moof`+`mdat`) and `bytes.slice(au_offset..)` is the bare AVCC
  access unit (zero-copy, for WebRTC later). Fragments are `Bytes`: shared, refcounted and **never copied per socket**
  (one exception, below). A subscriber holds only a **cursor** (`next_seq`); it reads `Bytes` clones from the window; a
  cursor older than the first retained `seq` ends with `lagged`. Because only the window stores data, the memory bound
  is real (section 7 formula).
- **Window rule.** The window holds whole GOPs, each starting at a keyframe. When a new keyframe arrives, the oldest GOPs
  are dropped while the window **without them** still spans at least `live.window_min_ms` = **3000** of media and **the
  retained bytes are over** `live.window_bytes` = **24 MiB**; the current GOP (the one in progress) is never dropped, so
  eviction never removes the keyframe a joiner needs. If the current GOP alone exceeds 24 MiB the hub **ends the epoch**
  (end reason `restarted`) and waits for the next keyframe. The cap is above the recorder's 16 MiB fragment flush
  (ADR 0005 section 2) so a legal GOP of the highest-bitrate stream (about 3.8 MB) fits six times over.
- **Epoch and loss are different.**
  - *Epoch end* (every subscriber's stream ends, the window is cleared, the next epoch starts at the next keyframe with
    `tfdt` 0 and `mfhd` 1): only an **SPS/PPS or codec change**, a **source stall of more than `live.source_stall_secs` =
    10 s** (reason `source_lost`), an oversize GOP (above), or process shutdown. MSE cannot change codec parameters
    mid-stream, so a new init segment means a new connection.
  - *Loss* (an RTP-loss `discontinuity` with unchanged parameters, a frame dropped by the tee budget, a frame the hub
    refused as oversize): the hub **drops frames until the next keyframe** and keeps the epoch. Subscribers continue;
    the tfdt jumps by the lost media time, so the player sees a gap and its live-edge policy (section 8) seeks over it:
    a visible skip, no reconnect. A subscriber joining during the dropped interval gets the window's valid prefix and
    then waits for the next keyframe.
  - *Client backoff rule.* A client that gets an end or an error reconnects after a jittered backoff of 0.5 s doubling to 8 s;
    the backoff **resets to 0.5 s once a connection has delivered media for at least 10 s**, and not otherwise, so a
    stream that dies at once does not hammer the server and one that ran for a while reconnects quickly.
- **B slices are sticky.** As in the recorder (`HoldReason::BFramesDetected`, ADR 0005 section 2), a frame that
  `core::video::contains_b_slice` reports ends the epoch and the hub refuses to publish until the process restarts; PTS =
  DTS is a precondition of the live fragments.
- **Which hubs run.** The `main` hub is a free tap of the stream the recorder already ingests, always on. The `sub` hub
  needs a second RTSP session per camera (ADR 0002 section 1 measured two clients, not a held sub session, risk 1). It is
  **on demand**: the first subscriber acquires a `SubLease`, the last release starts a `live.sub_linger_secs` = **30 s**
  timer. The handler waits at most `live.sub_start_secs` = **8 s** (twice the longest GOP in ADR 0002, plus session
  setup) for the init segment and the first keyframe **before** sending a response head or accepting an upgrade; on
  timeout it answers `503` with `Retry-After: 5` and `source_unavailable`. The wait holds a live permit (bounded by 8 s).
- **Codec.** H.264 only (ADR 0002: every camera). HEVC is out of scope: `422 codec_unsupported`.
- **Join.** A new subscriber gets the init segment, then the window from the **current GOP's keyframe** as one burst,
  then live fragments. Its cursor starts inside the current GOP, which is never evicted, so **the join burst cannot make a
  subscriber lag** (the lag test starts from the join point, not from the media time the window spans).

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

`mode=keyframes` sends the init segment and only the keyframes. It has **its own fragments**: when a keyframe arrives the
hub also builds a keyframe-view fragment (a second `Bytes`, counted in the 24 MiB window), with its own `mfhd` sequence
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
  section 2 said HTTP/2 is never negotiated; this amends it, and `server-auto` already compiles `h2` 0.4.20). WebSocket
  upgrades stay on HTTP/1.1: `enable_connect_protocol` is **not** called, so a browser never tries RFC 8441. The loopback
  plain listener stays `http1_only`; HTTP live there is for tools and development and is subject to the same caps
  (and to the HTTP/1.1 limit of about 6 browser connections, which is why the UI never uses it).
- **Why h2:** h2 multiplexes every live tile and every other `fetch` on one connection, so the HTTP/1.1 limit of about 6
  connections per host cannot starve the UI. An HTTP/1.1 fallback is allowed (an old client) and capabilities then
  recommend `ws`, which is also one connection per stream and so no better: such a client sees at most the remote
  per-principal count of tiles (section 7).
- **h2 parameters** (set on `Builder::http2()`): `max_concurrent_streams` **32** (8 tiles, a clip, ordinary requests),
  `initial_stream_window_size` **512 KiB** (about 4 ms of 1 Gbit/s but 4 s of the highest-bitrate stream, so a stalled
  reader blocks the pump long before memory grows), `initial_connection_window_size` **2 MiB**, `adaptive_window`
  **false**, `max_frame_size` **32 KiB**, `max_header_list_size` **16 KiB** (hyper's default, stated), `max_send_buf_size`
  **400 KiB** (hyper 1.12 server default, stated), `max_pending_accept_reset_streams` **20**, `keep_alive_interval` **20 s**
  with `keep_alive_timeout` **10 s** (dead peers are noticed without waiting for TCP).
- **A live stream is counted against the live caps, not against connection permits**: one h2 connection holds one of the
  256 permits however many streams it carries. The live-stream permit (section 7) is held by the response body and is
  released when the body is dropped, including on `RST_STREAM` and connection loss.
- Response `200`, `Content-Type: video/mp4; codecs="..."`, `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`,
  `Wardenlens-Live-Stream`, `Wardenlens-Live-Mode`; no `Content-Length`. Body: init segment, then fragments. The reader
  parses `size`+`type` of each box and reassembles (HTTP/1.1 chunks and h2 DATA frames do not align with fragments); the
  server writes one fragment per body frame.
- Unknown or duplicate query key, bad value, a query over 256 bytes: `400`. Unknown camera: `404`.
- Every end reason ends the body with a clean EOF (`restarted`, `lagged`, `source_lost`, `auth`, `shutdown`); HTTP cannot
  say why. The client reconnects (section 1 backoff rule) and learns the cause from the **REST camera state**
  (`GET /api/v1/cameras/{id}`), not from the event socket: ADR 0007 only reserves health and storage message names, and
  this ADR depends on none of them. A write that the peer does not take within the write timeout (section 7) is cut as a
  truncated body.
- The handler is built like the recordings download (ADR 0004 section 9): it returns when the head is built, a pump task
  owns the permit, a one-slot channel gives backpressure, and `TimeoutLayer`/`ConcurrencyLimit` do not cover the body.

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
  (text, binary, or a continuation) closes with `1008`**, matching ADR 0007 r3.
- **Outbound limits.** One send at a time: the task awaits each `send` (write + flush) before taking the next fragment.
  `write_buffer_size` **128 KiB**; `max_write_buffer_size` **2 x (MAX_SAMPLE_LEN + 4 KiB)** (about 16 MiB, so one 8 MiB
  sample plus box overhead always fits and a second cannot queue). Outbound binary is at most `MAX_SAMPLE_LEN + 4 KiB`
  (8 MiB + 4 KiB); outbound text at most 4 KiB. This write buffer is the one place a fragment is **copied** (the library
  copies the message into its buffer), so the per-socket term of the memory formula uses it.
- **Keep-alive.** The server pings every **20 s**; nothing received (pong included) for **50 s** closes with `1001`.
- **Close codes.** `1000` normal end (the `end` message carries the reason), `1001` idle, `1008` policy (a client data
  frame, origin, transport class), `1009` too big, `1011` internal, `1013` overload or lag (retry allowed), `4401`
  credential expired or revoked (log in again). (`1002` is not used: a malformed frame is the library's close.)
- **Video socket messages.** After the upgrade: one text message
  `{"v":1,"type":"init","mime":"video/mp4; codecs=\"avc1.PPCCLL\"","width":W,"height":H,"stream":"main|sub","mode":"all|keyframes"}`,
  then binary message 1 = `ftyp`+`moov`, then one binary message per fragment (message boundary = fragment boundary).
  The end is `{"v":1,"type":"end","reason":"restarted|lagged|source_lost|auth|shutdown"}` then a close.
- **Permit hand-off (correction).** hyper 1.12's `UpgradeableConnection` resolves at the `101`, so the connection permit of
  ADR 0004 section 9 is **freed at the upgrade**, not when the socket ends (the round-1 text, and ADR 0010's repeat of it,
  were wrong). Therefore the **WebSocket permits (live-stream permit and connection permit) are moved into the
  `on_upgrade` task** and held until it ends; a test (section 11) opens `cap + 1` sockets and asserts the last is refused
  and that closing one frees exactly one slot. The HTTP live path holds its live permit in the response body.

### 6. Authentication, CSRF and credential lifetime (all media routes)

Every route in this ADR goes through the same auth middleware as every other (SEC-10): a bearer token in `Authorization`,
or the session cookie of the login ADR. **A credential in the URL (query or path) is never accepted**; the trace layer
already redacts `Cookie` and `Authorization`. A bearer-token caller is not a browser with ambient credentials and is
unaffected by the rules below.

A cookie is attached by the browser to cross-site requests too, and `<video>`, `<img>` and `<a>` GETs carry no `Origin`,
and `Sec-Fetch-Site` is only sent to secure origins, so on its own it proves nothing. For a **cookie-authenticated**
request:

1. **HTTP routes** (`live`, `clip`, `recap`, `recordings/{id}/file`, `live/capabilities`) require the **CSRF request
   header of the login ADR** (a custom header a cross-site page cannot set without a CORS preflight, which the API never
   grants). Missing or wrong is `403` with the bare error body. The UI therefore reads media with `fetch` into MSE or a
   `Blob`, **never `<video src>` or `<img src>` with a cookie** (a cookie-only media URL cannot carry the header).
2. **`live/ws`** (a browser cannot set headers on a `WebSocket`) requires a strict `Origin`: exactly one header, present,
   and equal on **(scheme, lowercased host, effective port)** to the listener's own origin (the scheme is known: `https` on
   the TLS listener, `http` on loopback; default ports 443/80 are normalised) or an entry of `api.allowed_origins`
   (owned by the login ADR and shared with ADR 0007's socket, default empty, needed behind a proxy that rewrites `Host`).
   `null`, a malformed value, more than one header or a mismatch is `403`.
3. **When `Sec-Fetch-Site` is present** (any cookie-authenticated request) it must be `same-origin` or `none`; `same-site`
   and `cross-site` are `403` (a page on another port of the same host is same-site, so same-site is refused). The claim
   that browsers send it on every upgrade is **not** relied on: rules 1 and 2 stand alone.
4. **Order of checks: auth, then origin/CSRF header, then the per-principal cap, then the global cap.** A refused request
   never holds a permit (the caps are taken last, after every cheap refusal).

**Credential lifetime.** A long-lived response re-validates its credential every **30 s** through the verifier; the check
is **read-only** (it never touches a sliding expiry or `last_used`); failure ends the stream (`4401` on a WebSocket, a clean
EOF on HTTP). This applies to live streams, WebSockets, **clip responses and recording downloads** (so a revoked token
stops a long download within 30 s too; `recordings::download_segment` gains the same recheck in the same task).

### 7. Caps, memory and slow clients (relative to ADR 0004's 256 permits)

Each class has its own semaphore, acquired **after** every cheap refusal (section 6 rule 4) and released when the pump or
the upgraded task ends. Live caps count **every transport together** (HTTP, WebSocket, later WebRTC).

| class | default total | per principal | note |
|---|---|---|---|
| live video streams (all transports) | 32 | 16 | of which `remote` clients at most 8 in total and **4 per principal** |
| `/api/v1/events/ws` (ADR 0007) | its own `api.event_ws_max_connections` (1 to 64) | its own (4) | not set here; counted in the invariant |
| clip responses (section 10) | 4 | 2 | |
| recordings downloads | 8 | (existing) | `recordings::MAX_DOWNLOADS` |

*Principal* is the **token id for a bearer** and the **user id for a session** (ADR 0007 r3). Refusal over the
per-principal cap is **`429`** with `Retry-After: 5`; over a global cap **`503`** with `Retry-After: 5`; both with the bare
error body, and for a WebSocket before the upgrade.

**Invariant**, validated at config load by a pure core function: the sum of **every WebSocket and live class total**
(live streams, event sockets, clips, downloads) must not exceed **128**, half of the 256 connection permits, so ordinary
requests keep at least 128. With the defaults and the largest legal event bound (64) the sum is 32 + 64 + 4 + 8 = 108.
(h2 streams do not use connection permits; they are counted in the same sum so the rule stays simple and conservative.)

**Memory bound** (no site counts). With `H` hubs (at most two per camera), `S` live streams at the live cap, and:
`W` = window cap 24 MiB, `T` = tee budget 16 MiB, `B_ws` = per-WebSocket write buffer, at most `MAX_SAMPLE_LEN + 4 KiB`
(8 MiB + 4 KiB, one message), `B_h2` = h2 per-stream send buffer 400 KiB (the body hands `Bytes` by reference, no copy),
the worst case is

`M <= H x (W + T) + S x max(B_ws, B_h2)` = `H x 40 MiB + S x (8 MiB + 4 KiB)`.

With `S` = 32 that is about 256 MiB for sockets plus 40 MiB per hub, and the usual case is far below (a GOP of the
highest-bitrate stream is about 3.8 MB). Data exists in the window, the tee and the write buffers only; subscribers hold
cursors.

**Slow clients.** The hub never waits for a subscriber. A subscriber lags only by **leaving the window**: its cursor older
than the first retained `seq` ends the stream with `lagged`. A reader slower than the stream therefore costs nothing but
its own connection; the window spans at least 3 s plus the current GOP. The transport write has a **5 s write timeout**
(`live.write_timeout_secs`): a fragment the peer does not accept in that time drops the connection (`1013` or a truncated
body). The h2 per-stream window (512 KiB) and the WebSocket single in-flight send are the backpressure.

### 8. Local or remote: who may use which transport

The client **picks** the transport; the server **classes** the peer and **enforces** one rule: a `Remote` client may not use
HTTP live (`403 transport_not_allowed`); a `Local` client may use both. Both use the same auth, hub and caps.

- **Peer address.** `ClientClass::Local` when the address is in `live.local_networks`, default **loopback, RFC 1918
  (`10/8`, `172.16/12`, `192.168/16`), IPv6 unique-local `fc00::/7` and link-local (`169.254/16`, `fe80::/10`)**, with
  CGNAT `100.64.0.0/10` not local and a **global IPv6 address `Remote` unless an operator adds its prefix**. An IPv4-mapped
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
  forces it onto the WebSocket, which always works. The remote pool (8 total, 4 per principal) partitions bandwidth, not
  security.
- **Discovery.** `GET /api/v1/live/capabilities` (authenticated; CSRF header for cookies) returns
  `{"client_class":"local|remote","tls":true|false,"http_version":"h2|http/1.1","transports":["http","ws"],"recommended":"http|ws","streams":["main","sub"],"modes":["all","keyframes"],"limits":{"live_streams":32,"live_streams_per_principal":16,"remote_streams":8,"remote_streams_per_principal":4,"h2_max_concurrent_streams":32,"clip_max_span_secs":300,"clip_max_bytes":536870912,"recap_max_secs":30,"recap_window_secs":600}}`.
  `limits` are the effective configured values. `recommended` is `http` for a `Local` client on an h2 connection (or a
  loopback client), else `ws`. `transports` is an open list (`webrtc` joins it with spike #341).
- **Client live-edge policy** (also what the measurement used; the player task keeps it): `sourceBuffer.mode = 'segments'`;
  every 100 ms, if `currentTime` is outside the buffered range or more than 1.0 s behind its end, seek to `end - 0.15 s`
  (this also hops loss gaps); `playbackRate = 1.1` while more than 0.4 s behind, else 1.0; `play()`; every 10 s
  `remove(0, currentTime - 10)` (not exercised by the 14 s measurement; the player task tests it).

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

A **clip** is a range of whole recorded fragments, concatenated, with `mfhd` and `tfdt` rebased.

- **Route.** `GET /api/v1/cameras/{id}/clip?from=<rfc3339>&to=<rfc3339>` (the listing's format, `+` as `%2B`; there is **no
  `max_ms`**, it is dropped). Both required, `from < to`, and `to - from` at most `clip.max_span_secs` (**300**) else `400`;
  no recording in range `404`. Response `200 video/mp4` (init segment, then fragments) with `Content-Length` (computed
  from the plan), `Content-Disposition: attachment` only with `?download=1`, and the headers `Wardenlens-Clip-Start-Ms`,
  `Wardenlens-Clip-End-Ms` (UTC Unix ms of the first and last included fragment's media start and end) and, when the
  clip is shorter than asked, `Wardenlens-Clip-Truncated: codec_change|open_segment|max_secs|max_span` (the cap cuts the
  **end**, never the start). Streamed with the download pump (idle 30 s, a **clip permit**, cap 4), `clip.max_bytes` **512
  MiB** (`413` before any byte), the 30 s credential recheck, and no `Range` in v1.
- **Alignment.** Whole fragments only. **Start:** the fragment containing `from`, or, if `from` falls in a **gap** between
  segments, the first fragment starting at or after it. A clip must start on a sync sample: if that fragment's first
  sample is not a sync sample (an early-flushed fragment, ADR 0005 section 2), the start moves forward to the first
  later fragment, in this or a later segment, whose first sample is sync; if none exists in the range the request fails
  (`ClipError::NoSyncStart`, `422`), never an undecodable clip. **End:** the fragment containing `to`, or for a `to` in a gap
  the **last fragment ending at or before `to`**. So a clip can begin up to one GOP (3.5 s per ADR 0002) before `from` and
  end up to one GOP after `to`, unless the start moved forward; the headers state what was cut.
- **Pure cutter in core, not in `wardenlens-mp4`.** The `api` crate depends on core ports only (ADR 0004 section 8); making
  it depend on `wardenlens-mp4` would add an edge that ADR would have to amend, and the cutter needs no writer: it needs
  the box walk that already lives in `core::mp4box` plus byte patches. So `core::clip::plan_clip(segments:
  &[SegmentFragments]) -> Result<ClipPlan, ClipError>` is pure (ARCH-1). Per segment, in time order, it takes the `avcC`
  bytes, the timescale, `started_at_ms`, and the fragment table `(offset, moof_len, total_len, tfdt, duration_ticks,
  first_sample_sync)`; it returns `Header { init_bytes_range, mvhd_offset, mehd_offset, total_ticks }` then
  `Copy { segment, offset, len, new_mfhd_seq, new_tfdt, expect }` entries. `expect` carries what the executor re-verifies.
- **Rebase formula (correct form).** For fragment `j` of included segment `s`:
  `new_tfdt_j = tfdt_j - tfdt(first included fragment of s) + sum of duration_ticks of all included fragments of earlier
  segments`, and `new_mfhd_seq` counts 1, 2, ... over the clip. A start in the middle of a segment therefore gets **`tfdt`
  0** on its first fragment, and consecutive fragments abut with no overlap and no gap (a wall-clock gap between segments
  is not represented; the headers carry wall time). Test: a clip that starts at the third fragment of a segment and spans
  into the next segment has contiguous `tfdt` starting at 0, checked against the sum of durations.
- **Header.** The first segment's `ftyp`+`moov` bytes **as read from the file** (up to its first `moof`, at most
  `core::mp4box::MAX_PAYLOAD_LEN`), with `mvhd.duration` (32-bit) and `mehd.fragment_duration` (64-bit) overwritten by a
  pure `core::clip::patch_init_duration(&mut [u8], ticks)` that locates both fields with the box walk. (The mp4 crate's
  `InitSegment::duration_patch` only works on an init it built itself, so it is not reused; a total over `u32::MAX` ticks
  is `ClipError::DurationTooLarge`.)
- **Fragment table.** `core::mp4box::summarize` returns only a duration and a frame count, so the table needs a new walk
  in `core::mp4box` (`fragment_table`): per `moof` its offset, `moof` length, `mdat` length, `tfdt`, summed `trun`
  durations and whether the first sample's flags mark a sync sample, with the same bounds as the adoption parser (ADR 0005
  section 9, `MAX_FRAGMENTS`). It skips `mdat` by offset, so a 60 s segment costs about 30 small reads.
- **Race safety.** Planning and copying use **the same open handle** per segment (opened through the `SegmentFiles` port,
  which survives a tier move, ADR 0005 section 8). At most 32 segments are opened for one clip (more is `ClipError::TooManySegments`, `422`).
  The executor re-verifies in the **bytes it read**: the `moof` fourcc and length, the `mdat` header and length, and the
  `tfdt` equal the plan's `expect`; a mismatch or a **short read aborts the response** (a truncated body; with a known
  `Content-Length` the client sees the failure), and it **never pads**.
- **Refusals (`ClipError`, one variant per cause, ERR-6).** A segment whose `avcC` or timescale differs from the first
  included segment's **ends the clip there** (`Wardenlens-Clip-Truncated: codec_change`; the clip never splices two codec
  configurations); `NoSyncStart`, a `tfdt` that goes backwards, a segment `core::mp4box` cannot walk, more than
  `MAX_FRAGMENTS`, `TooManySegments`, `DurationTooLarge`, `Changed` (re-verification failed) are errors.
- **Recap.** `GET /api/v1/cameras/{id}/recap` = a clip of the camera's **latest closed event** from **2 s before the
  event's start** to the event's end, capped at `recap.max_secs` (default **30**, range 5-120; the cap cuts the end);
  `404 no_recent_event` if the latest closed event ended more than `recap.window_secs` (default **600**) ago. The 2x speed
  is a client `playbackRate`. **The open segment is not indexed** (ADR 0005 section 2: a row is inserted only after the
  file is closed), so a range that extends into it is served **up to the end of the last indexed segment** with
  `Wardenlens-Clip-Truncated: open_segment`, and the recap answers **`425 Too Early` with `Retry-After: 5`** when no indexed
  data covers the event's start yet. **Known limitation of v1:** a just-closed event is unavailable, or truncated, for up
  to the hard segment maximum (120 s with the defaults). Proposed follow-up (below): read the completed fragments of the
  open `.part` file. The route depends on an event store no ADR defines yet (ADR 0007's event model); this ADR fixes only
  how a recap maps onto the planner, and the clip route does not wait for it. The client fetches a recap once per event
  and loops it from a `Blob` (a 30 s clip of the highest-bitrate stream is about 32 MB).
- **Range playback / export in the UI** uses the same route, so a timeline scrub is a new clip request. HLS over the
  recorded fMP4 is possible later and is not decided.

### 11. Tests the implementing tasks must write

(Acceptance material, so the ADR's numbers are enforced.)

- **Transport matrix**: `{http h2, http loopback, ws} x {all, keyframes}` asserting the same init + fragment bytes from one
  hub; keyframes mode has its own `mfhd` sequence and a varying GOP follows the measured interval.
- **Hub**: (a) a **3.5 s GOP join test**: a subscriber joining at the end of a 3.5 s GOP receives the whole burst and is
  not marked lagged; (b) a subscriber that stops reading ends `lagged` only when its cursor leaves the window, and memory
  never exceeds the section 7 formula (tee byte budget, window, write buffers measured with a counting allocator in the
  test); (c) eviction never removes the current GOP's keyframe, and a GOP over 24 MiB ends the epoch; (d) **RTP loss**
  with unchanged parameters keeps every subscriber connected, drops to the next keyframe and the next fragment is a
  keyframe; an SPS change, a 10 s stall, a B slice (sticky) end the epoch; the client backoff resets only after 10 s of
  media; (e) recording keeps writing and its frames are byte-identical with 300 stuck live subscribers and with the tee
  budget exhausted; the forwarder awaits the recorder send.
- **Caps**: at each limit and limit+1 for every class in section 7, per principal (`429`) and global (`503`), including
  remote per-principal; **the WebSocket permit is held by the upgraded task**: the `cap + 1`th socket is refused and
  closing one frees one slot; an h2 `RST_STREAM` frees a live permit; a refused request (bad CSRF header, bad origin) never
  holds a permit (cap fully used, refusals still `403`, not `429`/`503`); revoking a token frees its slots within one
  recheck; the invariant validation rejects a sum over 128 and an event bound outside 1 to 64.
- **Cross-site (security)**: cookie + no `Origin` + no CSRF header on every cookie media route -> `403` with no permit
  taken; cookie + `Sec-Fetch-Site: same-site` and `cross-site` -> `403`; WS with no `Origin`, another host, another port,
  another scheme, `null`, two `Origin` headers -> no upgrade; a token in the query string is ignored (`401`); a bearer
  request without the CSRF header is accepted.
- **WebSocket limits**: any client text, binary or **continuation-fragmented** message (many 1-byte fragments that add up
  past 4 KiB, and one 4 KiB + 1 frame) closes `1008`/`1009` without buffering more than 4 KiB; one send at a time (a
  second fragment is not written before the first flush); `init`/`end` messages and close codes match section 5; the
  video socket never shares a cap with ADR 0007's event socket.
- **Classing**: a table test of section 8 including loopback peer + `X-Forwarded-For` -> `Remote`, untrusted peer + each
  forwarding header, multiple `X-Forwarded-For` lines joined in order, an all-trusted chain (leftmost), a malformed entry,
  `Forwarded` ignored for the address but `Remote`, IPv6 ULA and link-local `Local`, global IPv6 `Remote`, IPv4-mapped.
- **Query** (P4): `stream=main&stream=sub`, `mode=%00`, a 257-byte query -> `400`; a camera without a sub stream: default
  `main`, explicit `stream=sub` `404`; sub cold start over 8 s -> `503`.
- **Clips**: three segments with a codec change (clip ends there, header says so); a mid-segment start gives `tfdt` 0 and
  no overlap; `from`/`to` in a gap; an early-flushed non-sync first fragment (start moves forward, or `NoSyncStart`); every
  `mdat` is byte-identical to the source; a file replaced or truncated between plan and copy aborts (`Changed`/short read,
  never padded); the header duration equals the summed ticks (`patch_init_duration` on read bytes); a recap into the open
  segment is truncated with the header, and `425` when nothing is indexed; recheck ends a clip after revocation.
- **Browser test**: a headless-Chrome script (`scripts/tests/live-browser.test.sh`) serving synthetic video through the
  real hub over **TLS with h2** (self-signed test certificate, `--ignore-certificate-errors` for the test only) and over
  `wss`, asserting playback starts, p95 hub-to-glass latency under 1000 ms, a loss gap is skipped and an epoch change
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
| WebSocket server | axum's `ws` feature. axum 0.8.9's `Cargo.toml` lists it as `["dep:hyper", "tokio", "dep:tokio-tungstenite", "dep:sha1", "dep:base64"]` with `tokio-tungstenite` `0.29.0`, **`sha1` `0.10`** and **`base64` `0.22.1`**. `Cargo.lock` has `sha1` 0.11.0 only (used by the onvif crate), so `ws` brings **a second `sha1` (0.10) and its `digest` 0.10 line** into the tree; `base64` 0.22.1 is already locked next to the workspace's 0.23.1. | record `cargo info` facts for `tokio-tungstenite`, `sha1` 0.10 and the new transitive crates (version, licence, owners, last release), run `cargo deny` (`bans` for duplicates must be reviewed, `licenses`, `sources`), add `ws` to axum's features with `default-features = false`, keep `tokio-tungstenite` features minimal (no TLS, no `connect`, no deflate). Not observed here (no network query). |
| HTTP/2 | `hyper-util` `server-auto` already enables `http2`; `h2` 0.4.20 is in the tree | set the h2 parameters of section 4; no new crate. |
| TLS | in-process rustls, owned by the login ADR (rustls 0.23.46 is locked) | ALPN `h2`, `http/1.1`; this ADR adds no TLS dependency. |
| Hand-rolled RFC 6455 | rejected | framing, masking, close and fragmentation are a classic bug source. |
| `wardenlens-live` crate | new, no new external crate | core, mp4, tokio `sync`/`time`. |
| Browser player | plain JavaScript, no build step | `fetch` + MSE, WebSocket + MSE; no wasm toolchain. |

## Open risks

1. **Permanent sub-stream session** per camera is not measured (ADR 0002 measured two clients, not a held one). The sub hub
   is on demand; the first task repeats the two-client check with a held sub session on each vendor.
2. **Safari and iPhone.** Safari's MSE differs (`ManagedMediaSource`; iPhone before 17.1 has no `MediaSource`), and a clip
   has no `Range`. Not tested; the player must feature-detect and, where MSE is missing, fall back to a keyframes still
   or a clip `Blob`. **Owning task:** the browser player task (Downstream tasks), which must also decide with ADR 0010
   whether iPhone is supported at all.
3. **Latency was measured on loopback with plain HTTP/1.1 and `ws`**, synthetic encoder, one client. TLS, h2 and the LAN
   path are the shipped path and are **not measured**; the browser test (section 11) measures them in CI. A congested
   link adds RTT and TCP head-of-line stalls; the write timeout and `lagged` are the protection.
4. **`mode=keyframes` playback** (clamped durations, gaps) was designed, not measured.
5. **Reverse proxies.** One that buffers streamed bodies breaks HTTP live (WebSocket is the answer; `Remote` is
   WebSocket-only). Without `api.trusted_proxies`, any proxied request still carries a forwarding header and is `Remote`;
   a proxy that strips the headers makes every client look local, so the remote pool does not apply (the total cap does).
6. **The event store is not designed here** (ADR 0007's model): the recap route waits for it.
7. **Memory** is bounded by the section 7 formula, not small: 40 MiB per hub plus up to 8 MiB per live WebSocket.
8. **A clip is up to one GOP longer on each side** (or starts later after a non-sync fragment); read the headers.
9. **The 30 s credential recheck** is a window in which a revoked token can still stream or download.
10. **Plan deviation:** the plan routes live video through `/api/v1/ws`; this ADR puts video on per-stream sockets and
    leaves pushes to ADR 0007. It also adds a second transport, as ruled.
11. **Just-closed events** are unavailable to recaps for up to a segment (section 10).

## Owner actions

1. **Approve axum's `ws` feature** (adds `tokio-tungstenite`, a second `sha1` 0.10 and its `digest` line; Dependencies).
   The implementing task records the facts and the `cargo deny` result. No installation is needed for the ADR itself.
2. **Confirm the browser-test gate policy**: skip visibly without Chrome locally, fail in CI and with
   `WARDENLENS_REQUIRE_BROWSER=1`. This host has Chrome 158; the CI image must provide one (GitHub-hosted Ubuntu runners
   preinstall it; not checked here).
3. **Confirm the deviations** in risk 10 and the HTTP/2 amendment to ADR 0004 section 2.
4. **The login ADR must own** the TLS listener (ALPN `h2`, `http/1.1`), the config-load refusal of a non-loopback bind
   without TLS, the CSRF header, and `api.allowed_origins`; this ADR consumes them.
5. No wasm target or `wasm-bindgen-cli` is needed.

## Downstream tasks

(Proposed; numbers are assigned when the tickets are created. Each carries "Amended by ADR 0008".)

| task | what the ADR fixes for it |
|---|---|
| core: live ports, config, clip planner | `LiveSource`/`LiveSubscription`/`SubSessionControl`, `Stream`, `Mode`, `ClientClass`, `LiveLimits`, every default and bound in sections 1, 4-8; the classifier (section 8); the cap-sum validation (<= 128, event bound 1-64); `core::clip` (`plan_clip`, `patch_init_duration`, `ClipError`) and `core::mp4box::fragment_table` |
| mp4: live sample fragmenter helper | section 2 (one `Fragment::write` per frame; keyframe-view fragment with its own `mfhd`) |
| live crate and tee | section 1: window as the only store, cursors, epoch/loss rules, byte-budgeted tee, on-demand sub hub |
| api: accept loop, TLS/h2 and HTTP live | `serve_connection_with_upgrades`, h2 parameters, `live` and capabilities routes, caps, pump, CSRF/Origin rules |
| api: video WebSocket | section 5 limits, permit in the `on_upgrade` task, close codes, recheck |
| api: clips and recap | section 10 (recap waits for the event store) |
| **follow-up: recap of the open segment** | read the completed fragments of the open `.part` file (or the hub window) so a just-closed event is available |
| browser test and player | section 8 policy, section 11 browser test (TLS + h2, `wss`), iPhone/Safari path (risk 2) |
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
| Keyframes mode: own bytes and `mfhd`, varying GOP, B-slice stickiness (reviewer, adversary) | sections 1, 3 |
| api to mp4 edge vs ADR 0004 section 8 (adversary) | section 10: planner in core; header amendment |
| `LiveSubscription` associated type; sub-stream start port; `summarize` gap; `duration_patch` on read bytes (reviewer, adversary) | section 1 ports; section 10 header and fragment table |
| Capabilities `limits`, sub cold-start timeout, no-sub fallback, drop `1002` (adversary) | sections 8, 1, 4, 5 |
| iPhone/Safari path; ADR 0010 reconciliation (adversary) | section 6 rule 1 (fetch into MSE); risk 2 with owning task |
| No site count in the memory bound (reviewer) | section 7 formula in `H` and `S` |
| Inline the harness; correct the run count (reviewer) | section 9; Appendix A |
