# 0008. Live video, clips and the WebSocket protocol

- Status: proposed
- Date: 2026-11-29
- Ticket: #274 (epic #17)
- Amends: ADR 0004 sections 8 and 9 (accept loop, connection budget, streamed bodies, `Origin`), ADR 0002 "Consequences"
  (per-camera connection budget). Builds on ADR 0005 sections 2 and 3 (segment layout). The login model that decides
  what a credential is (sessions next to tokens) is a separate ADR, referred to here as "the login ADR" (planned as
  ADR 0009, not yet written); this ADR only needs "one auth choke point that yields an authenticated principal".

Cameras are referred to by their ADR 0005 bitrate class, never by name (ARCH-7). Examples use `192.0.2.x`
(TEST-NET-1) or `*.invalid`. Crate facts come from files already in the local cargo registry cache
(`axum-0.8.9`, `hyper-util-0.1.21`, read on 2026-11-29); **no crate was installed, downloaded or queried over the
network for this ADR**, so facts about `tokio-tungstenite` that are not in `axum`'s `Cargo.toml` are left for the
implementing task to observe (section 9). The measurement in section 8 used synthetic video only.

## Context

The plan document wants a live grid in the browser at about 1 s latency with no re-encoding (ADR 0003: main streams
are never decoded), recorded ranges and "motion recaps" cut from the recordings without re-encoding, and a
WebSocket at `/api/v1/ws` that pushes events, camera health and storage alerts. The ADRs so far fix a read-only API on
HTTP/1.1 with bearer tokens (ADR 0004), a hand-written accept loop with a 256-permit connection semaphore, 64
in-flight requests, a 30 s handler timeout, a 64 KiB request body limit, and a body-streaming pattern with an idle
timeout for downloads (ADR 0004 section 9, `recordings` module). Recordings are fMP4 segments of 10-290 s (60 s
default) with one `moof`+`mdat` per GOP, `default-base-is-moof`, `tfdt` v1, PTS = DTS, no `sidx` (ADR 0005 sections 2
and 3). The ingest crate delivers `core::video::Frame` (AVCC, `is_keyframe`, 90 kHz timestamp, optional parameter
sets, `discontinuity`) to the recorder through a bounded channel.

Owner rulings for epic #17 (2026-11-28, binding), the one that applies here:

> Live video: fMP4 over WebSocket for internet clients, and HTTP streaming on the local network.

So **both transports are built**, they read the same hub, go through the same auth layer (SEC-10) and have the same
caps. This ADR also has to say how a client is classed as local or remote.

Constraints: no decode or re-encode on any path; recording must never be slowed by a viewer (the recorder is the
product, live is a guest); every limit bounded (SEC-2/3); no secret in a URL; plain HTTP/1.1 stays the only HTTP version
(ADR 0004 section 2); `unsafe` forbidden; the host has Chrome 158 for tests but no wasm toolchain.

## Options

1. **fMP4 over HTTP streaming only** (a long-lived chunked `GET`, read with `fetch` + MSE in the browser and with the
   existing hyper client by staging). Pro: same auth, limits and streaming pump as `/recordings/{id}/file`; TCP gives
   backpressure; no new dependency. Con: some reverse proxies and tunnels buffer or time out long chunked responses,
   which matters on the internet path. **Not enough alone because of the owner ruling; kept for the local network.**
2. **fMP4 over WebSocket only** (the plan's line). Pro: survives proxies and tunnels; message framing; a JSON side
   channel. Con: new dependency, an upgrade path through the accept loop, an `Origin` check, and the staging client
   would need a WebSocket client. **Not enough alone for the same reason; kept for the internet path.**
3. **Both, one hub, one handler core** (the owner ruling). Cost: two thin transport adapters over one stream
   abstraction; one test matrix with the transport as a parameter. **Chosen.**
4. **LL-HLS** (playlists of short parts). Rejected: about 3 requests per part, playlist blocking-reload semantics,
   a second muxing/packaging layer, and LL-HLS latency of 2-3 s in practice; it buys CDN compatibility we do not need.
5. **WebRTC** (DTLS/SRTP, ICE, a media stack). Rejected for now: a large new attack surface, needs NAT traversal and
   a TURN story on the internet path, and cameras send H.264 that we would have to re-packetise; the plan keeps it
   "later". Nothing here prevents adding it as a third transport over the same hub.
6. **One multiplexed WebSocket carrying JSON push and all video** (the plan's single `/api/v1/ws`). Rejected: head-of-line
   blocking (one slow tile stalls every tile and the alerts), one backpressure domain, a custom stream-multiplex
   framing, and per-stream caps become impossible to state. Video gets one socket per stream (section 4); `/api/v1/ws`
   stays text-only. **This refines the plan line "Live video goes as fMP4 over WebSocket" and the owner should see it.**

## Decision

### 1. Pipeline: one hub per stream, two transport adapters

```
ingest Frame --tee--> recorder (unchanged, never waits for live)
                 \--> LiveHub(camera, stream) --> subscriber --> HTTP chunked body   (local)
                                                            \--> WebSocket binary messages (remote or local)
```

- **Crate and ports.** A new adapter crate `wardenlens-live` (depends on core, mp4 and tokio `sync`/`time` only; no
  dependency on recorder, ingest or api, ADR 0004 section 8 stays a tree). Core gets the port the API uses: a
  `LiveSource` trait (`subscribe(&CameraId, Stream, Mode) -> impl Future<Output = Result<LiveSubscription, LiveError>> + Send`,
  generics, never `dyn`, the ADR 0004 convention) and the pure types `Stream { Main, Sub }`, `Mode { All, Keyframes }`,
  `ClientClass { Local, Remote }`, `LiveLimits`. The composition root (`serve`) builds the hubs and the tee.
- **Tee that cannot hurt recording.** The cli forwards each frame from the supervisor channel to the recorder channel
  first, and to the hub with `try_send` into a channel of 256 frames. A full hub channel drops the frame and marks the
  hub's epoch as broken (below); the recorder is never awaited by the hub. The extra copy of the frame costs a memcpy
  (about 1 MB/s for the highest-bitrate main stream in ADR 0005).
- **Hub state per stream:** the current epoch's `InitSegment` bytes (`mp4::init_segment`), a retained window of
  fragments as `Arc<[u8]>` (shared by every subscriber, so N viewers cost no extra copy), a `tokio::sync::broadcast`
  of `(seq, tfdt, is_sync, Arc<[u8]>)`.
- **Epoch.** An epoch is one run of frames with one codec configuration and no discontinuity. A frame with
  `params: Some(..)` that differs from the current ones, a `discontinuity`, a dropped hub frame or a source loss ends the
  epoch: every subscriber's stream ends (reason `restarted`), the window is cleared, and the next epoch starts at the next
  keyframe with `tfdt = 0` and `mfhd` sequence 1. MSE cannot change a track's codec parameters mid-stream, so a new
  init segment means a new connection; the client reconnects.
- **Retained window.** Always the current GOP from its keyframe, extended to at least 3 s of media, capped at 24 MiB
  (above the recorder's own 16 MiB fragment cap, ADR 0005 section 2). Exceeding the cap evicts the oldest fragments;
  a subscriber that needed an evicted fragment ends with reason `lagged`.
- **Which hubs run.** The `main` hub is a free tap of the stream the recorder already ingests, so it is always on.
  The `sub` hub needs a second RTSP session per camera (ADR 0002 section 1 measured that a second client is tolerated
  with main plus sub; it did not measure a permanent sub session, see risks). It is **on demand**: started by the first
  subscriber, stopped 30 s after the last (`live.sub_linger_secs`). A sub subscriber that arrives with no running hub
  waits for the first keyframe (at most one GOP, 1-3.5 s per ADR 0002); after that it joins like any other subscriber. A camera without a
  configured sub stream answers `404` for `stream=sub`; the API never silently substitutes `main`.
- **Codec.** H.264 only (ADR 0002: every camera). The init segment already carries `avcC`. HEVC is out of scope and
  would be a new `mime`; the API answers `422 codec_unsupported` for a stream it cannot carry.
- **Join.** A new subscriber gets the init segment, then the retained window starting at the keyframe, as one burst, then
  live fragments. The client jumps to the live edge (section 7). The burst is at most one GOP (the highest-bitrate
  camera: about 3.8 MB, ADR 0005 section 2).

### 2. Fragmenting live: one fragment per access unit

- Live fragments contain **one sample** (one frame): `moof` (mfhd, traf: tfhd, tfdt v1, trun with one sample) + `mdat`,
  written by the existing `mp4::Fragment::write(sequence, base_media_time, &[sample], out)`; no new box code. Overhead
  is 100 B `moof` + 8 B `mdat` header = **108 B per frame**: at 25-30 fps about 22-26 kbit/s, 0.25 % of the
  highest-bitrate main stream and about 11 % of the lowest (0.19 Mbit/s, the static-scene VBR case in ADR 0005). Accepted.
- The reason is latency, measured in section 8: a fragment cannot leave before it is complete, so a per-GOP fragment adds
  up to one GOP (here 2 s) and the time to first frame was 1.46-1.52 s instead of 61-177 ms.
- `tfdt` = the 90 kHz media time of the epoch (first frame of the epoch = 0), from the same `MediaClock` the recorder
  uses (ADR 0005 section 2, so camera RTP time is unwrapped and bounded the same way); `duration` of a sample is the
  difference to the next frame's time, held back by exactly one frame (so the hub is one frame behind the camera), and
  the last duration repeats if the epoch ends. PTS = DTS (the recorder already refuses B-frames, `HoldReason::BFramesDetected`;
  a live hub that sees a B slice ends the epoch and refuses to publish, with the same check `core::video::contains_b_slice`).
- `Content-Type` and the WebSocket `init` message carry the MSE string `video/mp4; codecs="avc1.PPCCLL"` where `PP`,
  `CC`, `LL` are lowercase hex of `profile_idc`, the constraint flags and `level_idc` from `SpsInfo`.

### 3. Keyframes-only mode (cheap idle tiles)

`mode=keyframes` sends only the epoch's init segment and the single-sample fragments whose sample is a keyframe. The
sample duration is the interval to the previous keyframe (initially 2 s), clamped to 0.5-5 s, so the tile shows a still
image that refreshes once per GOP with no decode on the server and a bitrate of a few percent of the stream. The
client does not need to know the mode. `mode=all` (default) sends every access unit. A stall/gap behaviour of Chrome
at the clamped duration is **not measured here**; the player task has an acceptance test for it (section 10) and the
fallback is a still snapshot route, which this ADR does not define.

### 4. HTTP transport (local network)

`GET /api/v1/cameras/{id}/live?stream=main|sub&mode=all|keyframes` (default `stream=sub`, `mode=all`).

- Response `200`, `Content-Type: video/mp4; codecs="..."`, `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`,
  chunked, no `Content-Length`. Body: init segment, then fragments, as a plain concatenation of boxes. Because HTTP
  chunks do not align with fragments, the reader parses `size`+`type` of each box and reassembles (the prototype
  client does this with 8 lines of JS); the server writes each fragment as one body frame so alignment is the common case.
- Unknown query key, duplicate key, bad value, or a query over 256 bytes: `400`. Unknown camera or no such stream: `404`.
- The stream ends with a clean chunked EOF for every end reason (`restarted`, `lagged`, `source_lost`, `auth`, `shutdown`);
  HTTP cannot say why. Clients reconnect with jittered backoff 0.5 s doubling to 8 s and learn the cause from the
  `/api/v1/ws` `health` topic. A lagging or slow client is cut by the write timeout (section 6) as a truncated body
  only when the TCP write itself stalls; hub-detected lag is a clean EOF (the client cannot tell and does not need to).
- The handler is built like the recordings download (ADR 0004 section 9, `recordings` module): it returns once the head is
  built, a pump task owns the permit, a one-slot channel gives backpressure, and `TimeoutLayer`/`ConcurrencyLimit` do not
  cover the body, so the pump has its own write timeout and holds a **live-stream permit** until it ends.

### 5. WebSocket transport (internet) and `/api/v1/ws`

Two routes, both `GET` with a WebSocket upgrade (HTTP/1.1, RFC 6455), both text-and-binary only as described:

| route | frames | purpose |
|---|---|---|
| `/api/v1/cameras/{id}/live/ws?stream=&mode=` | binary: fMP4; text: JSON control | one socket per video stream |
| `/api/v1/ws` | text only (JSON) | push of events, camera health, storage alerts |

Common rules for both:

- **Subprotocol.** The client must offer `Sec-WebSocket-Protocol: wardenlens.v1`; the server selects it, otherwise `400`.
  `wardenlens.v2` would be a breaking change and is negotiated by the same header, so old and new clients coexist.
- **No compression** (`permessage-deflate` is not offered): H.264 does not compress, it costs CPU, and compression of
  attacker-influenced text next to secrets is the CRIME/BREACH shape we avoid.
- **Message size limits.** Inbound (client to server): text only, at most **4 KiB** per message and frame; a binary or
  oversized inbound message closes with `1003`/`1009`. Outbound JSON at most 64 KiB; outbound binary at most
  `MAX_SAMPLE_LEN + 4 KiB` (8 MiB + 4 KiB, the mp4 crate's per-frame cap plus box overhead; the init segment is smaller than 4 KiB).
- **Keep-alive.** The server sends a WebSocket `ping` every **20 s**. A connection from which nothing (data, ping or
  pong) was received for **50 s** is closed with `1001`. Browsers answer pings automatically.
- **Inbound rate.** A token bucket of 20 messages/s with a burst of 40 per connection; beyond it the connection closes
  with `1008`.
- **Close codes.** `1000` normal end (the `end` message carries the reason), `1001` idle, `1002` protocol error or
  unsupported `v`, `1003` binary inbound, `1008` policy (rate, origin, transport class), `1009` too big, `1011` internal,
  `1013` overload/lag (the client may retry), `4401` credential expired or revoked (the client must log in again).

**Authentication and CSWSH.** The upgrade request goes through the same auth middleware as every route (SEC-10): a
bearer token in `Authorization`, or the session cookie of the login ADR. A browser cannot set `Authorization` on a
`WebSocket`, so the browser path is the session cookie; **a credential in the URL (query or path) is never accepted**
(it would reach logs, history and referrers), and the trace layer already redacts `Cookie` and `Authorization`.
Because a cookie is sent by the browser on a cross-site `WebSocket` too, the handler also checks, **after** auth and
**before** accepting the upgrade:

1. exactly zero or one `Origin` header; more than one is `403`;
2. if the credential is a **cookie**, `Origin` must be present; a request with a bearer header may omit it (not a
   browser, or the browser did not attach the credential);
3. a present `Origin` must be `scheme://host[:port]` whose `host[:port]` equals the request's `Host` header, or is in the
   operator list `api.allowed_origins` (default empty; needed behind a proxy that rewrites `Host`); `null`, a
   malformed value or a mismatch is `403` with the bare error body;
4. `Sec-Fetch-Site: cross-site`, when present, is `403` (defence in depth, browsers send it on the upgrade).

The same rules 1, 3 and 4 apply to the HTTP `live` route when a cookie is used (it is a safe method, but an unsolicited
cross-site `GET` would otherwise open a long stream and consume a permit). `Host` is not an allow-list in v1; DNS
rebinding cannot reach the session cookie (scoped to the real host) and gets `401` without a bearer token.

**Credential lifetime.** A socket or stream outlives the request that authenticated it, so every long-lived connection
re-validates its credential every **30 s** through the same verifier; failure ends it with `4401` (WebSocket) or a clean
EOF (HTTP). A token revoked with `wardenlens token revoke` therefore stops a running stream within 30 s.

**`/api/v1/ws` envelope.** Every message is one JSON object with `"v":1` and `"type"`. Unknown fields are ignored
(additive changes do not bump `v`); an unknown `type` from the client gets `error` with `code:"unknown_type"` and the
connection stays open; an unsupported `v` closes with `1002`.

Server to client:

| `type` | fields | when |
|---|---|---|
| `hello` | `server_time_ms`, `boot_id` (16 lowercase hex, random per process), `limits` (`max_inbound_bytes`, `max_subscriptions`, `ping_secs`) | first message, always |
| `subscribed` | `id`, `topics` | reply to `subscribe` |
| `unsubscribed` | `id`, `topics` | reply to `unsubscribe` |
| `event` | `topic`, `seq` (u64, per topic, with `boot_id`), `data` | a pushed fact |
| `resync` | `topics` | the server dropped messages for these topics: refetch state over REST |
| `error` | `id` (if the request had one), `code`, no free text | a refused request |
| `bye` | `reason` | before a server-initiated close |

Client to server: `subscribe` and `unsubscribe` with `{"v":1,"type":"subscribe","id":1,"topics":["health","events:<camera-id>"]}`
(`id` optional, an integer 0..2^31-1, echoed). Nothing is pushed until the client subscribes.

Topics: `events` and `events:<camera-id>`, `health` and `health:<camera-id>`, `storage`. The `<camera-id>` part is a
core `CameraId` (validated, never echoed unvalidated). At most **32** topics per connection, a topic string at most 64
bytes. Payloads reuse the REST DTOs (`data` of `health` is the camera status DTO, of `storage` the storage DTO, of
`events` the event DTO of the future events epic), so there is one schema; the message types are registered as `utoipa`
components so the committed `docs/openapi.json` (drift test, #280) covers them. OpenAPI 3.1 cannot describe the socket
itself, so the sequence above is the contract and a `docs/api/ws.md` may restate it.

**Backpressure.** Per connection one outbound queue of at most **256 messages and 256 KiB**. Health messages are
coalesced to the latest per camera at most once per second; storage alerts likewise. Overflow drops the queued messages,
records the affected topics, and sends one `resync` listing them as soon as the socket accepts it. A socket that cannot
accept a message within `ws.write_timeout` (**10 s**) is closed with `1013`. Pushes are notifications, REST is the
source of truth: a client that sees a `seq` gap or a `resync` refetches.

**Video socket specifics.** After the upgrade the server sends one text message
`{"v":1,"type":"init","mime":"video/mp4; codecs=\"avc1.PPCCLL\"","width":W,"height":H,"stream":"main|sub","mode":"all|keyframes"}`,
then binary message 1 = `ftyp`+`moov`, then one binary message per fragment (message boundary = fragment boundary, so
the client appends it unchanged). The end is `{"v":1,"type":"end","reason":"restarted|lagged|source_lost|auth|shutdown"}`
then a close. The only client messages are `ping`-level; any text beyond 4 KiB, or any binary, closes the socket.
Video sockets carry no push topics.

### 6. Caps, budget and slow clients (relative to ADR 0004's 256 permits)

A WebSocket or live HTTP stream keeps its **connection permit** (ADR 0004 section 9) for its whole life, because the
connection future with upgrades resolves only when the upgraded stream ends. They do **not** hold a `ConcurrencyLimit`
slot or fall under the 30 s handler timeout once the response head is out (those cover the handler future only). Each
class therefore has its own semaphore, acquired **before** the upgrade or the head and released when the pump ends:

| class | default total | per credential | note |
|---|---|---|---|
| live video streams (HTTP + WS together) | 32 | 16 | of which at most 8 for `remote` clients |
| `/api/v1/ws` push sockets | 32 | 2 | one tab plus one reconnecting |
| clip responses (section 9) | 4 | 2 | |
| recordings downloads | 8 | (existing) | `recordings::MAX_DOWNLOADS` |

Refusal at a cap is `503` with `Retry-After: 5` and the bare error body (for a WebSocket this happens before the
upgrade, so the browser sees a failed handshake). **Invariant** (a pure check in core config validation, tested):
the sum of the totals must not exceed **128**, half of the 256 connection permits, so ordinary requests always have at
least 128 permits. The defaults sum to 76. "Per credential" is the token id or the session id; a credential that is
revoked frees its slots with its connections (30 s recheck).

**Slow clients.** The hub never waits for a subscriber. A subscriber has a position in the broadcast; if it falls behind
more than **256 fragments or 3000 ms of media**, or needs an evicted fragment, its stream ends with `lagged`. The
transport write also has a **5 s write timeout** (`live.write_timeout_secs`) after which the connection is dropped
(`1013` or a truncated body). So a slow reader costs at most one retained window of shared memory, never a queue of its own.
A camera that delivers no frame for `live.source_stall_secs` = **10 s** ends the epoch with `source_lost`.

### 7. Local or remote: who may use which transport

The client **picks** the transport; the server **classes** the peer and **enforces** a minimal rule.

- **Classing.** `ClientClass::Local` when the peer address is in `live.local_networks` (default: loopback, RFC 1918,
  IPv6 unique-local and link-local, using the same pure classifier as the bind-address check of ADR 0004 section 9, with
  CGNAT `100.64.0.0/10` **not** local), otherwise `Remote`. The peer address is the TCP peer (`ConnectInfo`). The
  `X-Forwarded-For` header is read **only** when the TCP peer is in `api.trusted_proxies` (default empty); then the
  client is the right-most entry that is not itself a trusted proxy, and any malformed list classes the request `Remote`.
- **Enforcement.** `Remote` clients may use only the WebSocket transport; `GET .../live` from a `Remote` peer is `403`
  (`transport_not_allowed`). `Local` clients may use both. Both transports use the same auth, the same hub and the same
  caps; `Remote` additionally shares the pool of 8.
- **Why this is fail-safe.** It is not a security boundary: both transports authenticate identically. Misclassifying a
  remote client as local only lets it use HTTP too (it is still authenticated and counted); misclassifying a local
  client as remote only forces it onto the WebSocket, which always works. Behind a TLS reverse proxy on the same host
  with `api.trusted_proxies` unset, every client looks local, so the remote pool of 8 does not apply; the total
  cap still does. That is a documented residual, fixed by setting `api.trusted_proxies`.
- **Discovery.** `GET /api/v1/live/capabilities` (authenticated, read-only) returns
  `{"client_class":"local|remote","transports":["http","ws"],"recommended":"http|ws","streams":["main","sub"],"modes":["all","keyframes"],"limits":{...}}`
  so the UI never guesses. `recommended` is `http` for local, `ws` for remote.
- **Client live-edge policy** (also the policy the measurement used; the player task keeps it): `sourceBuffer.mode =
  'segments'`; every 100 ms, if `currentTime` is outside the buffered range or more than 1.0 s behind its end,
  seek to `end - 0.15 s`; `playbackRate = 1.1` while more than 0.4 s behind, else 1.0; call `play()`; and every 10 s
  `remove(0, currentTime - 10)` so the buffer stays bounded (not exercised by the 14 s measurement; the player
  task must test it).

### 8. Measurement: latency of both transports in headless Chrome

Question: what does each transport add between the hub and the glass, and what does per-GOP fragmenting cost? Host:
Chrome 158.0.8127.36 (`/usr/bin/google-chrome`), ffmpeg with `libx264`, Python 3.14 stdlib, 4 cores, loopback only. A
throwaway harness (about 120 lines of Python and 40 of HTML/JS, kept in a `mktemp -d` directory under the session
scratchpad and **deleted afterwards**) did the following: it ran one `ffmpeg` as the "camera" and a hub that parsed its
output into fragments, kept the last GOP, and served each client the init segment plus that GOP as a burst and then
live fragments, over (a) an HTTP/1.1 chunked response read with `fetch` + a box reassembler and (b) a hand-written
RFC 6455 binary-message socket. The page used MSE (`sourceBuffer.mode = 'segments'`) and the live-edge policy of
section 7, and for each presented frame computed `latency = (performance.timeOrigin + expectedDisplayTime) - hub_arrival_time_of_that_fragment`
(`requestVideoFrameCallback`; the server and the browser share the host clock; the first 30 % of each 14 s run is
discarded). So it measures **hub to glass**; the camera, RTSP and ingest parts are not in it.

Synthetic source (no camera, no real video):

```
ffmpeg -loglevel error -re -f lavfi -i testsrc2=size=1280x720:rate=25 -c:v libx264 -preset ultrafast \
  -tune zerolatency -bf 0 -g 50 -profile:v high -pix_fmt yuv420p -video_track_timescale 90000 \
  -movflags +empty_moov+default_base_moof+frag_every_frame -f mp4 pipe:1     # per access unit
  # per GOP: replace frag_every_frame with frag_keyframe
google-chrome --headless=new --no-sandbox --disable-gpu --user-data-dir=<mktemp dir> --no-first-run \
  --disable-background-networking --disable-component-update --disable-sync \
  --autoplay-policy=no-user-gesture-required http://127.0.0.1:<random port>/
```

Results, three runs each (`ttff` = page load to first presented frame; milliseconds):

| transport | fragment | ttff (3 runs) | p50 (3 runs) | p95 (3 runs) | max (3 runs) | samples/run |
|---|---|---|---|---|---|---|
| HTTP chunked | per AU | 177, 141, 92 | 368, 438, 367 | 383, 629, 381 | 387, 662, 392 | 248-262 |
| WebSocket binary | per AU | 69, 61, 67 | 363, 364, 360 | 378, 377, 372 | 386, 392, 378 | 256-257 |
| HTTP chunked | per GOP (2 s) | 1479, 1462, 1483 | not meaningful | not meaningful | not meaningful | 5 |
| WebSocket binary | per GOP (2 s) | 1508, 1519 | not meaningful | not meaningful | not meaningful | 4-5 |

Reading:

- **Per access unit, both transports give the same steady latency, about 360-370 ms at p50 and below 400 ms at p95**
  (one HTTP run had a p95 of 629 ms, a transient we did not reproduce in the other two). The floor of about 335 ms is the
  player policy (hold 0.15-0.4 s behind the buffered end) plus one 40 ms frame and the compositor, not the transport.
  Both are well inside the plan's "about 1 s".
- HTTP's time to first frame was 92-177 ms against 61-69 ms for WebSocket; the harness's JS reassembly with
  `Uint8Array` concatenation is a likely cause, so this is **not** evidence about the transports. A join burst of up to a
  GOP was in play in both.
- **Per GOP is rejected:** the first frame appears after about 1.5 s, and a frame cannot be sent before its GOP ends,
  so the latency is the GOP length (2 s here, up to 3.5 s on the cameras in ADR 0002) on average half of it plus the
  rest. The per-frame latency estimate for GOP mode in the harness had 26-32 samples and negative minima (it had to
  infer the start of the stream), so it is recorded as unusable and the argument rests on the time to first frame and on
  the structure of the fragment.
- Not measured, and so open: a throttled or lossy link (no `tc` without root), many simultaneous clients, `mode=keyframes`,
  a real camera's variable frame rate, and Chrome on a machine with a real GPU.

### 9. Clips, recaps and range playback (no re-encoding)

A **clip** is a keyframe-aligned range of recorded fragments, concatenated, with timestamps rebased.

- **Route.** `GET /api/v1/cameras/{id}/clip?from=<rfc3339>&to=<rfc3339>[&max_ms=<n>]` (the listing's `from`/`to` format,
  ADR 0005 section 7 and `recordings` module; `+` in an offset must be `%2B`). Both required, `from < to`, and
  `to - from` at most `clip.max_span_secs` (**300**) else `400`; a range with no recording is `404`. Response `200`
  `video/mp4` (a complete fMP4: init segment then fragments), with `Content-Length` (it is computable from the plan before
  streaming), `Content-Disposition: attachment` only when `?download=1`, and two headers stating what was actually cut:
  `Wardenlens-Clip-Start-Ms` and `Wardenlens-Clip-End-Ms` (UTC Unix ms of the first and last included fragment's media
  start and end). Streamed with the same pump as a download (idle timeout 30 s, a **clip permit**, cap 4), with a
  `clip.max_bytes` of **512 MiB** (`413` if the plan exceeds it, before any byte is sent). No `Range` support in v1 (a
  clip is a body, not a seekable file); the open risk below names Safari.
- **Alignment.** Whole fragments only (never an edit inside a GOP). The first fragment is the one whose interval contains
  `from` (so the clip begins up to one GOP, at most 3.5 s per ADR 0002, earlier than asked), the last is the one
  containing `to` (so it can end up to one GOP later). The player seeks inside the clip to the exact `from`.
- **Pure cutter in `wardenlens-mp4`.** `plan_clip(segments: &[SegmentFragments]) -> Result<ClipPlan, ClipError>` takes, per
  segment in time order, the init-segment `avcC` bytes, the segment's `started_at_ms` and its fragment table
  `(file_offset, moof_len, total_len, tfdt, duration_ticks, first_sample_sync)`, and returns a plan: `Header(Vec<u8>)` (the
  first segment's `ftyp`+`moov` with the exact duration through the existing `InitSegment::duration_patch`) followed by
  `Copy { segment, offset, len, new_mfhd_seq, new_tfdt }` entries. The executor in the API reads each range from the
  segment file (through the existing `SegmentFiles` port, 64 KiB chunks on the blocking pool) and patches **only** the
  `mfhd` sequence number (4 bytes) and the `tfdt` base time (8 bytes) at known offsets inside the copied `moof`.
  Sample data and `trun` are copied byte for byte. `new_tfdt` = original `tfdt` minus the segment's first `tfdt` plus a
  running offset equal to the media time of all earlier included fragments, so the clip is contiguous in media time even
  if there was a wall-clock gap between segments (the gap is not represented; `Wardenlens-Clip-*` give wall times).
- **The fragment table** comes from a header-at-a-time scan using the `core::mp4box` machinery (ADR 0005 section 9), which
  skips `mdat` by offset, so a 60 s segment costs about 30 small reads. The index does not store fragment tables in v1;
  if the scan shows up in measurements, a later ticket may cache it.
- **Refusals (`ClipError`, one variant per cause, ERR-6).** A segment whose `avcC` differs from the first included
  segment's, or whose track timescale is not 90 000, **ends the clip at that segment** (the response is shorter than
  asked and says so in `Wardenlens-Clip-End-Ms`; the clip never splices two codec configurations); a segment that
  `core::mp4box` cannot summarise, a fragment whose first sample is not a sync sample at a segment start, a `tfdt` that goes
  backwards, or more than `MAX_FRAGMENTS` are errors (`500`/`422`). A segment being moved between tiers is opened
  through the existing port (the open handle survives the move, ADR 0005 section 8).
- **Recap.** `GET /api/v1/cameras/{id}/recap` = a clip of the camera's **latest closed event** from **2 s before the
  event's start** to the event's end, capped at `recap.max_secs` (default **30**, range 5-120); `404 no_recent_event` if
  the latest closed event ended more than `recap.window_secs` ago (default **600**, the plan's 10 minutes). The 2x speed
  of the plan is a client `playbackRate`; the server does not change timing. The route **depends on an event store
  that no ADR defines yet**; this ADR fixes only how the recap maps onto the clip planner. The route and its tests
  belong to the events epic; the clip route does not wait for it. The client fetches a recap once per event and loops it
  from a `Blob`, so eight tiles do not refetch every loop (a 30 s clip of the highest-bitrate stream is about 32 MB).
- **Range playback / export in the UI** uses the same route (`from`/`to`), so a timeline scrub is a new clip request.
  HLS playlists over the recorded fMP4 would be possible later because the segments are already fMP4, but nothing here
  needs them and they are not decided.

### 10. Tests the implementing tasks must write

(Acceptance material, so the ADR's numbers are enforced.) One table-driven transport matrix `{http, ws} x {all, keyframes}`
asserting the same init+fragment byte sequence from one hub; cap tests at each limit and at limit+1 for every class in
section 6, including "revoking a token frees its slots within one recheck period"; slow-client tests (reader that
stops, reader that reads one byte per second) end with `lagged` or the write timeout without growing memory beyond the
window; an epoch test (SPS change, discontinuity, dropped hub frame, B slice) ends every subscriber and the next join
starts at a keyframe; recording keeps writing and its frame order is byte-identical with 300 stuck live subscribers; CSWSH
tests: no `Origin` with a cookie, `Origin` of another host, `null`, two `Origin` headers, `Sec-Fetch-Site: cross-site`,
a token in the query string (ignored, `401`), each refused with no upgrade; a hostile-component test (P4) of the query
(`stream=main&stream=sub`, `mode=%00`, 257-byte query); a clip test over three segments including a codec change, a
tfdt rebase check against `core::mp4box::summarize`, and a "bytes of every `mdat` are identical to the source" check;
an `/api/v1/ws` test for each message type, a 4 KiB+1 text message, a binary message, 41 messages in a second, 33
subscriptions, and `resync` after a forced queue overflow. **Browser test:** a headless-Chrome script
(`scripts/tests/live-browser.test.sh`) serving synthetic video through the real hub, asserting playback starts, p95
hub-to-glass latency under 1000 ms for both transports, and that an epoch change recovers. It looks for
`$WARDENLENS_CHROME`, then `google-chrome`, then `chromium`; with none found it prints `SKIP: no headless browser
(set WARDENLENS_REQUIRE_BROWSER=1 to fail)` and exits 0, and it **fails** when `WARDENLENS_REQUIRE_BROWSER=1` or `CI=true`,
so the skip is never silent in CI. The gate prints the skip line in its summary.

## Consequences

- Easier: one hub feeds recorder-independent live video for every transport and for staging (a plain hyper client
  reads `GET .../live`, no WebSocket client dependency there); cheap idle tiles from the main hub's keyframes with no
  sub-stream session; clips and recaps are byte-copies, so a 30 s recap costs a file read and no CPU; every cap and
  timeout is a named number.
- Harder: **two transports** to test and keep byte-identical; the accept loop must change to
  `serve_connection_with_upgrades` (ADR 0004 section 9 names `serve_connection`; `hyper-util` 0.1.21's `auto::Builder`
  has it, and `http1_only` stays, since WebSocket needs only HTTP/1.1); the per-frame `moof` overhead (108 B); a player
  that owns a live-edge policy; a new crate; a new dependency (below).
- ADR 0004 section 9's "cookies are not used" and "no CORS headers are emitted" stay true for CORS; the cookie model is the
  login ADR's. The `Origin` rules above are new and apply to the WebSocket and cookie-authenticated live routes only.
- ADR 0004 section 9's "streamed bodies are #62's" gains a second owner: live streams are owned by this ADR's tasks and
  follow the same pump pattern.

## Dependencies

| item | decision | what the implementing task must do |
|---|---|---|
| WebSocket server | axum's `ws` feature (`axum` 0.8.9's own `Cargo.toml` lists it as `["dep:hyper", "tokio", "dep:tokio-tungstenite", "dep:sha1", "dep:base64"]`; `tokio-tungstenite` requirement `0.29.0`). `sha1` 0.11.0 and `base64` 0.23.1 are already in the tree. | record `cargo info` facts (version, licence, owners, last release, features), run `cargo deny`, add `ws` to axum's feature list with `default-features = false`, and keep `tokio-tungstenite`'s own features minimal (no `native-tls`, no `rustls-tls`, no `connect`, no deflate). Not observed here (no network query was made). |
| Hand-rolled RFC 6455 | rejected | frame parsing, masking, close handshake and fragmentation are a classic source of bugs; the maintained crate is the safer choice. |
| `wardenlens-live` crate | new, no new external crate | core, mp4, tokio `sync`/`time`. |
| Browser player | plain JavaScript, no build step | MSE objects are used from JS; no wasm toolchain is needed. If the UI ADR later chooses Rust/WASM for the UI, the player stays a small JS module behind it. |

## Open risks

1. **Permanent sub-stream session** per camera is not measured (ADR 0002 measured two clients, not a held one). The sub hub
   is on demand to limit this; the first task must repeat the two-client check with a held sub session on each vendor.
2. **Safari** (and iOS) has a different MSE (ManagedMediaSource, no `MediaSource` on iPhone before 17.1) and its `<video>`
   wants `Range` for files, which the clip route does not offer. Not tested; the player must feature-detect.
3. **Latency was measured on loopback**, with a synthetic encoder with no camera jitter and one client. A congested Wi-Fi or
   internet link adds RTT and TCP head-of-line stalls; the 5 s write timeout and the `lagged` end are the only
   protection, and the live-edge policy lets a stalled player catch up at 1.1x.
4. **`mode=keyframes` playback** (duration clamping, gaps) was designed, not measured.
5. **Reverse-proxy setups.** A proxy that buffers chunked bodies breaks the HTTP transport (the WebSocket is the answer;
   `Remote` is WebSocket-only for this reason). Without `api.trusted_proxies` the remote pool does not apply.
6. **The events epic is not designed**: the recap route, the `events` topic payload and `event` DTO are placeholders until
   it is. This ADR fixes only the mapping and envelope.
7. **Tee memory.** Hubs keep up to 24 MiB each; with five main hubs and the sub hubs that is at most about 240 MiB in the
   worst case, though normally the current GOP (about 4 MB for the biggest stream). It is bounded, not small.
8. **A clip is up to one GOP longer on each side** than asked, so a privacy-sensitive consumer must read
   `Wardenlens-Clip-Start-Ms`/`End-Ms`.
9. **The 30 s credential recheck** is a window in which a revoked token can still stream.
10. **Plan deviation:** the plan says live goes over `/api/v1/ws`; this ADR puts video on per-stream sockets and keeps
    `/api/v1/ws` text-only (option 6). It also adds a second transport, as ruled.

## Owner actions

1. **Approve `axum`'s `ws` feature** (adds `tokio-tungstenite`, section "Dependencies"). The implementing task records its
   facts and `cargo deny` result in its PR. No installation is needed for the ADR itself.
2. **Confirm the gate policy for the browser test**: skip with a visible message when no Chrome/Chromium is found
   locally, fail in CI and when `WARDENLENS_REQUIRE_BROWSER=1`. This host has Chrome 158 at `/usr/bin/google-chrome`; the
   CI image must provide a Chrome (preinstalled on the GitHub-hosted Ubuntu runners; not checked here).
3. **Decide whether you want the deviation in risk 10** (separate video sockets, text-only `/api/v1/ws`).
4. No wasm target or `wasm-bindgen-cli` is needed by this ADR.

## Downstream tasks

(Proposed; numbers are assigned when the tickets are created. Each task carries "Amended by ADR 0008".)

| task | what the ADR fixes for it |
|---|---|
| core: live ports and config | `LiveSource`, `Stream`, `Mode`, `ClientClass`, `LiveLimits` and every default and bound in sections 5-7; the pure `local_networks`/XFF classifier; the cap-sum validation (`<= 128`) |
| mp4: live sample fragmenter helper and `plan_clip` | section 2 (one `Fragment::write` per frame, 108 B) and section 9 (pure planner, `ClipError`, tests) |
| live crate and tee | hub, epoch, retained window, `broadcast`, on-demand sub hub, `try_send` tee in `serve`, no effect on the recorder |
| api: accept loop and HTTP live | `serve_connection_with_upgrades`, `live` route, capabilities route, caps, pump, origin/`Sec-Fetch-Site` check |
| api: WebSocket | `live/ws` and `/api/v1/ws` per sections 5 and 6, close codes, recheck, schema components |
| api: clips and recap | section 9; recap waits for the events epic |
| browser test and player | section 7 policy, section 10 browser test and gate degrade |
