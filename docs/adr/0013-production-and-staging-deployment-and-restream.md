# 0013. Production and staging deployment, and the staging restream

- Status: proposed
- Date: 2026-12-05
- Ticket: #279 (epic #17)
- Amends: ADR 0002 "Consequences" (what the camera-side client count is after cut-over), ADR 0004 section 8 (one new adapter crate,
  `restream`), ADR 0005 sections 6 and 8 (an optional archive, a byte cap and an age limit on the hot tier, both only without an archive).
  Builds on ADR 0008 (the live endpoint staging reads, sections 1, 4, 6, 7, 8), ADR 0009 (TLS, tokens, roles, cookie names, section 3.3 and
  section 8), ADR 0016 (the TLS provider and the pinned connector, section 4a) and ADR 0012 (`cameras.allow_changes`, `cameras.lent`,
  section 11; on the #278 branch, not merged when this was written). ADR 0014 (operating modes, #345) and ADR 0015 (Tailscale, #372) are
  not merged: the constraints this ADR puts on them are in "Constraints on other ADRs".
- ADR number: 0013 is the number the ticket title reserves. `origin/main` holds 0000 to 0011 and 0016; 0012 is on the open #278 branch
  (`docs/278-adr-vendor-drivers`); #345 (ADR 0014) and #372 (ADR 0015) are open spikes. No number clashes.

Cameras are never named (ARCH-7). Rates come from ADR 0005 section 10 by reference. Examples use `*.example` names and RFC 1918 example
addresses where the address class matters (a TEST-NET address is not `Local` in ADR 0008 section 8, so it would be a wrong example).
Facts about the code are from the tree at `origin/main` f049aaf, read on 2026-12-05. **Nothing was installed or downloaded, no docker command
was run, and `/srv/wardenlens`, `/etc/wardenlens`, the real config and port 8080 were not touched.** The one measurement (Measurements)
uses synthetic frames only.

## Context

After the cut-over (plan: AgentDVR stops once the web UI shows live cameras and recording has run stably for 48 h) there are always two
Wardenlens instances on one host: a **production** instance the owner uses and a **staging** instance that runs the next release. The
plan fixes the shape: compose projects `wardenlens-prod` and `wardenlens-staging`, staging on port 8443 with an orange `STAGING` badge,
staging storage in its own directory with a 50 GB cap on the SSD, 24 h retention and no archive, own config, database, vault key and
tokens, camera changes off in staging, and staging pulling its video from production's local re-stream so the cameras see one client.
The questions the ticket asks: how the two run side by side, how staging gets video, what happens when production is down, how staging is
authorised to read production, and how its camera changes are kept off.

What the tree gives us, and what it does not:

- **A live endpoint exists** (ADR 0008 section 4): `GET /api/v1/cameras/{id}/live?stream=&mode=` returns the init segment, one fragment per
  access unit, and a final `wlnd` end-reason box. It is bearer-token authenticated, counted against the live caps, and served over TLS on
  any non-loopback listener (ADR 0009 section 8.1). ADR 0008's own "Downstream tasks" already assign the client side to ticket #328.
- **The ingest supervisor already retries a source** with the core `Backoff` and `ConnectionPolicy` (2 s to 5 s, 180 s budget before
  `Degraded`, background retries at the cap afterwards; `crates/wardenlens-ingest/src/supervisor.rs`). A `StreamSource` only has to open a
  stream of core `Frame`s.
- **`wardenlens-ingest` depends on core only** (ADR 0004 section 8), and only `cli` and named adapters may depend on `wardenlens-tls`
  (ADR 0004 section 8 as amended by ADR 0016). An HTTPS client with a pinned certificate therefore cannot live in `ingest`.
- **The storage policy cannot express staging's limits.** `storage.archive_root` is required, the hot tier is governed by a percentage
  floor and a move-to-archive age (`hot_max_age`, which never deletes), and with no archive the planner deletes only to hold the floor
  (ADR 0005 section 6, case 2). There is no byte cap and no retention age. At the reference rate (ADR 0005 section 10: 205.09 GB per day)
  50 GB holds about 5.9 h, so the cap, not the 24 h age, is what binds at that rate.
- **The existing `compose.yaml` is a single project** (`name: wardenlens`, bridge network, one published port, one image `wardenlens:local`
  built in place, no TLS secrets although ADR 0009 requires them off loopback).
- ADR 0009 section 3.3 already names staging's session cookie differently and cites this ADR; section 6.4 already puts
  `service.environment` in the session bootstrap for the badge.

Owner rulings that bind this ADR (2026-11-28, epic #17), reflected exactly: UI login amends ADR 0004 section 9 (sessions, Argon2id,
admin/viewer roles, CSRF, throttling, optional rustls TLS; **tokens keep working**, which is what lets staging use one); vendor cloud
accounts amend ADR 0002 section 4 (not touched here); **live video is fMP4 over WebSocket for internet clients and HTTP streaming on the
local network** (staging is a local client and uses the HTTP transport, section 3.2). Plan rules reflected: production applies camera
changes only after approval; **staging never changes cameras unless a camera is explicitly lent to it**; staging is orange and says
STAGING.

## Options

### Q1. How does staging get video?

1. **Staging reads production's live fMP4 endpoint** (ADR 0008) with a viewer-role token, through a new `StreamSource`. No new protocol, no
   second container; the same auth, caps and limits as the UI; cameras keep one Wardenlens client. Cost: staging recordings are a copy
   of the live path, not of production's recorded segments (the tee can drop frames production recorded, ADR 0008 section 1), and production
   spends one live slot per staging stream.
2. **An RTSP server inside production** (hand-rolled RTSP/RTP server). **Rejected**: a new protocol implementation and a new listener to
   protect, in the process that records. It would need its own authentication (RTSP digest or basic against the token store), its own
   caps and its own TLS (`rtsps`) to satisfy the owner's "TLS off localhost" ruling, and it would duplicate the fMP4 path that exists.
3. **A restream sidecar (go2rtc or MediaMTX) shared by both.** **Rejected**: (a) it must hold every camera credential, a second place
   that keeps camera secrets outside the vault (ADR 0006); (b) if production reads through it, a third-party process sits in the recording
   path; if only staging reads through it, the cameras see production **and** the sidecar, two clients, which is what option 4 gives with
   less machinery; (c) its auth and limits are not ours; (d) a second container and image to build, scan and pin.
4. **Staging connects to the cameras directly.** **Rejected as the default**: it doubles the client count. ADR 0002 section 1 proved two
   clients per camera (AgentDVR plus one test client), not three, and Wardenlens' own on-demand sub session and vendor event drivers
   (ADR 0008 open risk 1, ADR 0012) already add sessions. **Kept as a per-camera opt-in** (`restream.direct`) for driver work.

### Q2. Compose layout

1. **Two standalone files** (`compose.yaml` for production, `compose.staging.yaml` for staging), each with its own `name:`. Chosen.
2. **One file with profiles.** Rejected: one `.env` serves both, `docker compose up` without `--profile` starts neither or both, and a
   tooling test cannot assert "staging mounts no archive" on a file that must contain the archive for production.
3. **A base file plus an override.** Rejected: compose merges lists, so an override cannot remove production's archive or state mount from
   staging without `!reset` (compose 2.24 or later), and a forgotten `!reset` silently mounts production paths into staging.

### Q3. How does staging reach production on the host?

1. **A dedicated, `internal: true` bridge network created once by the owner, with fixed addresses.** Chosen. No host address, no NAT, no
   exposure.
2. **Through production's published LAN port** (staging connects to the host's LAN address). Rejected: the path goes out of the bridge and
   back through NAT (hairpin behaviour depends on the Docker version and the userland proxy), depends on the LAN address, and production sees
   the bridge gateway as the peer.
3. **`network_mode: host` for both.** Rejected here: ADR 0009 section 8.8 prefers it only for the `tailscale serve` deployment, the
   bind addresses of two instances would have to differ by hand, and the plan's reason for host networking (WS-Discovery multicast)
   does not apply to staging, which never discovers.

### Q4. How is staging's 50 GB cap and 24 h retention enforced?

1. **Two new config keys and a planner rule** (`storage.hot_max_bytes`, `storage.hot_retention_secs`; Decision 7). Chosen.
2. **A separate 50 GB filesystem or project quota for `/srv/wardenlens-staging`.** Rejected as the *only* mechanism: it needs a host
   change and root, it still gives no 24 h retention, and the percentage floor would then be a percentage of 50 GB. It stays a legal extra
   hardening the owner may add (nothing in this ADR depends on it).
3. **Rely on the percentage floor.** Rejected: at a 25 % floor on a 932 GB volume it never engages at 50 GB.

### Q5. How is staging seeded?

1. **Export and import of the camera list only** (no credentials, no users, no tokens, no sessions). Chosen.
2. **Copy production's `index.db` and `vault.db`.** Rejected: it copies password hashes, token digests, live sessions, the per-install CSRF
   key (ADR 0009 section 3.2) and the encrypted vault; staging's own vault key could not open the vault, and a leaked staging copy would
   expose production's logins.

## Decision

### 1. Two compose projects, standalone files

| | production | staging |
|---|---|---|
| file | `compose.yaml` | `compose.staging.yaml` |
| `name:` and `-p` | `wardenlens-prod` | `wardenlens-staging` |
| env file | `.env` | `.env.staging` (both match `.env*`, git-ignored and `.dockerignore`d) |
| image | `wardenlens:${WARDENLENS_TAG:?}` | `wardenlens:${WARDENLENS_TAG:?}` |
| `build:` | none | none |
| published port | `${WARDENLENS_LAN_ADDR}:443` to container `8080` | `${WARDENLENS_LAN_ADDR}:8443` to container `8080` |
| GPU | `deploy.resources.reservations.devices` (all, as today) | **none** (Phase 1 and 2 code does not use the GPU; sharing with a VRAM cap is Phase 3) |
| `mem_limit`, `memswap_limit` | none (as today) | `4g`, `4g` |
| `cpus`, `pids_limit` | none | `2.0`, `512` |
| `oom_score_adj` | `0` | `500` (a host OOM kills staging first) |
| `restart`, `stop_grace_period`, `user`, `read_only`, `cap_drop`, `security_opt`, `tmpfs`, `ulimits`, `logging`, `healthcheck` | as the current `compose.yaml` | **identical** (a tooling test compares the two files on exactly this list) |

- **No `:latest`, no `:local`, no default for the tag**: `${WARDENLENS_TAG:?set WARDENLENS_TAG}`. A production tag matches
  `^v[0-9]+\.[0-9]+\.[0-9]+$`, a staging tag `^main-[0-9a-f]{12}$` (12 hex digits of the commit); compose cannot check this, the promote
  script does (Decision 8).
- **Always pass `-p`** (the file's `name:` is the second line of defence): a mistyped command without `-p` would otherwise use the
  directory name.
- The current `name: wardenlens` project becomes `wardenlens-prod`. There are no named volumes (all bind mounts), so the rename moves no
  data; the live deployment must be taken down under its old project name first (Owner actions).
- Production gains the two TLS secrets (`wardenlens_tls_cert`, `wardenlens_tls_key`) that `docs/config.docker.toml` already names and ADR 0009
  section 8.8 requires; both projects get them from their own files.
- **The healthcheck is the container's own** (`wardenlens health`, ADR 0016 section 4a). It must **never** depend on the restream:
  production down means degraded cameras in staging, not an unhealthy staging container in a restart loop.
- **Dependency is one-way.** Staging reads production; production never reads staging and never `depends_on`s it. Either can start
  first; staging's cameras stay degraded until production serves.

### 2. Host paths, ports, secrets and the isolation rule

| item | production | staging |
|---|---|---|
| hot root (host) | `/srv/wardenlens/recordings` | `/srv/wardenlens-staging/recordings` |
| archive | `/srv/wardenlens/archive` | **none: no `archive_root`, no bind mount** |
| state (index and vault) | `/srv/wardenlens/state` | `/srv/wardenlens-staging/state` |
| config file | `/etc/wardenlens/wardenlens.toml` | `/etc/wardenlens-staging/wardenlens.toml` |
| vault key | `/etc/wardenlens/key/vault.key` | `/etc/wardenlens-staging/key/vault.key` (a **different** key) |
| TLS pair | `/etc/wardenlens/tls/{cert,key}.pem` | `/etc/wardenlens-staging/tls/{cert,key}.pem` (own key, same local CA, same SAN names) |
| restream token | none | `/etc/wardenlens-staging/key/restream.token` |
| restream pin | none | `/etc/wardenlens-staging/tls/production-leaf.pem` (a **copy** of production's certificate) |
| in-container paths | as `docs/config.docker.toml` | same mount points, so one image and one config shape |
| in-container API port | `8080` (TLS) | `8080` (TLS) |
| browser origin | `https://nvr.example` (port 443 implied) | `https://nvr.example:8443` |
| `allowed_origins` | `["https://nvr.example"]` | `["https://nvr.example:8443"]` |

- **The isolation rule (tooling-testable, #329).** The staging file mounts **no** path that equals or lies under `/srv/wardenlens` or
  `/etc/wardenlens` **by path component**, and mounts no archive. A string-prefix test is wrong: `/srv/wardenlens-staging` starts with
  `/srv/wardenlens`. The test splits on `/`, compares components, and has a case with exactly this pair. Production mounts nothing under
  the staging roots. Production's certificate reaches staging only as the copy above (a public file; staging mounts nothing from
  production's directories); the operator's deploy hook copies it after every rotation.
- **Ports.** Published by Docker on `${WARDENLENS_LAN_ADDR}` (default `127.0.0.1`, never `0.0.0.0` by default, as today). The container
  keeps the wildcard bind and `api.allow_unspecified_bind = true` (ADR 0004 section 9 as amended; ADR 0015 owns whether that survives).
  Because the WebSocket `Origin` comparison includes the effective port (ADR 0009 section 4.2), staging's `allowed_origins` names `:8443`.
  Cookies are per host, not per port; the staging cookie name differs already (ADR 0009 section 3.3). HSTS is per host name and covers
  both ports, which is harmless because both are https (ADR 0009 section 8.7).
- **Staging is LAN-only.** It is not part of the remote-access setup (no `tailscale serve` mapping, no forwarded port) unless the owner
  adds one by hand; ADR 0015 should list it as not exposed.
- **One secret, one owner.** Staging's vault key, TLS key and restream token are separate files with the ADR 0006 / ADR 0009 section 8.3
  rules (regular file, owned by the service uid, no group or other bits).

### 3. The restream: what staging reads, and from where

**3.1 Topology.** Both projects join one external network, created once by the owner:
`docker network create --internal --subnet <rfc1918-/29> wardenlens-restream`. Both files declare it `external: true` and give their
service a fixed address on it (`ipv4_address: ${WARDENLENS_RESTREAM_PROD_IP}` and `${WARDENLENS_RESTREAM_STAGING_IP}`); each also keeps its
own default network for the published port (a published port does not work on an internal network). **The subnet must be inside the
`Local` class of ADR 0008 section 8** (RFC 1918 by default). Otherwise production answers `403 transport_not_allowed` and staging reports
`restream_class` (3.6). Production sees the peer as the staging address on this network, class `Local`.

**3.2 Request.** Staging opens one HTTP/1.1 connection per stream (TLS 1.3 only, ALPN `http/1.1`, no resumption):

```
GET /api/v1/cameras/<camera id>/live?stream=main&mode=all HTTP/1.1
Host: <production ip>:<port>
Authorization: Bearer <token>          (marked sensitive; never logged, never in a URL)
Accept: video/mp4
User-Agent: wardenlens-restream
```

No cookie, no `Origin`, no CSRF header (a bearer caller is not a browser, ADR 0008 section 6), no redirect following (any `3xx` is a
protocol failure), no proxy (the client reads no `*_proxy` variable), no DNS (the upstream is an IP literal).

- **Which stream.** The camera's **main** role is `stream=main`. The sub role is requested (`stream=sub`) only when staging itself has a
  consumer for it (its `SubSessionControl` lease, ADR 0008 section 1); production then opens its on-demand sub session, the same as for a
  viewer. This keeps staging at one extra live slot per camera and no extra RTSP session in the common case.
- **Why HTTP/1.1.** One connection per stream is what a plain hyper client does with no new dependency (`wardenlens-onvif` already uses
  the hyper client); h2 would add a per-connection stream budget of 12 media streams with 10 live (ADR 0008 section 4) for no benefit; the
  WebSocket needs a client library the workspace does not have (ADR 0008 Consequences: staging is "a plain hyper client", no
  WebSocket client). A `Local` peer may use HTTP live (ADR 0008 section 8).
- **Response checks** (anything else is a failure with the reason in 3.6): status `200`; `Content-Type` begins `video/mp4`;
  `Wardenlens-Live-Stream` equals the requested stream and `Wardenlens-Live-Mode` is `all`; response head at most 16 KiB; no
  `Content-Length`-framed body shorter than a box.

**3.3 Trust: a pinned certificate, never an unverified one.** The client uses the pinned connector of ADR 0016 section 4a: TLS 1.3 only,
the handshake completes only if the server's end-entity certificate is byte-equal to the pinned leaf, the TLS 1.3 handshake signature is
still verified against the pinned key, name, chain, validity and EKU are skipped, the server name is the literal IP. **The leaf comes from
`restream.pin_file`**, read through `wardenlens-fsutil` by the ADR 0009 section 8.3 loader (owner, no final-component symlink, one opened
descriptor, 64 KiB and 4-certificate caps) **at every connection attempt**, so a rotated production certificate needs only the deploy
hook's copy, not a staging restart. `wardenlens-tls` exposes the existing `pinned_probe_connector` for this; #328 may add the neutral name
`pinned_leaf_connector` and keep the old one as a one-line wrapper. **No new verifier code is written**, so no new BadSignature surface;
#328 repeats ADR 0016 section 4a obligations 1 to 3 at the restream level (accepts the configured leaf, refuses another leaf with the same
name, refuses the right leaf presented with another private key).

**3.4 Authorisation: a viewer-role token.** On the production host the operator creates one token for staging:
`wardenlens token create --name <label> --role viewer` (ADR 0009 section 1: tokens keep working; there is no API to mint tokens). The
plaintext is shown once and goes into `/etc/wardenlens-staging/key/restream.token` (mode 0400 or 0600, owned by the service uid, at most
256 bytes, one optional trailing newline, printable ASCII, begins `wl_`). It never appears in argv, the environment, a compose file, a
shell history or a log (SEC-6, ADR 0006 section 6); the exact command sequence is #329's, with the requirement stated. The file is **read
at every connection attempt**, so a rotated token needs no restart. Revocation (`wardenlens token revoke <id>`) stops a running stream
within 30 s (ADR 0008 section 6); staging sees `wlnd` code 4 or a `401` and reports `restream_auth`.

- **What the token can do, stated.** A `viewer` token reads everything a viewer reads (cameras, recordings, events, live), not only live
  video. Staging runs newer, less-verified code than production, so a compromised staging can read production video. Mitigations: one
  dedicated token for staging (revoke it alone), the internal network (no route to the LAN from that path), pinned TLS, and the caps
  below. The proper fix is a narrower scope (open risk 1, follow-up F1); ADR 0009 has only the two roles, so this ADR does not invent a
  third.
- **Caps it consumes on production.** Each staging stream is one live stream of `live.max_streams` (default 32) and of the token's
  `live.max_streams_per_principal` (default 16), and one of the 256 connection permits. **Rule: staging cameras (main streams plus any
  sub leases) must not exceed `live.max_streams_per_principal`, and production's `live.max_streams` must leave room for the people who
  watch.** At 16 the limit is 16 concurrent staging streams; over it production answers `429` and staging reports `restream_busy`. More
  cameras need more tokens, which v1 does not support (open risk 2).

**3.5 Parsing the response.** The body is untrusted input (SEC-2, like a camera). A new pure streaming reader in `core::mp4box` (name
`LiveBoxReader`, no I/O) turns bytes into events; an `ingest` module `restream` wraps it as a `StreamSource`/`FrameSource`.

| rule | value |
|---|---|
| box header | 8 bytes, size and type; **size 0, size 1 (largesize) and sizes 2 to 7 are refused**; the maximum box size is `MAX_SAMPLE_LEN + 4 KiB` (8 MiB + 4 KiB, ADR 0008 section 4) |
| order | `ftyp`, `moov` once, then `moof` + `mdat` pairs, then `wlnd`; anything else out of order (a second `moov`, an `mdat` without `moof`, a `moof` before `moov`) is a protocol failure |
| unknown boxes | skipped (never passed on) provided the size is within the bound; the same refusals apply to their sizes |
| `ftyp` + `moov` | together at most 64 KiB; must hold a single H.264 video track with `mdhd` timescale 90 000 (`wardenlens_mp4::TIMESCALE`); the `avcC` must have a 4-byte length prefix (`lengthSizeMinusOne` 3) and exactly one SPS and one PPS, each at most `MAX_PARAM_SET_BYTES` (4096) |
| `moof` | at most 4 KiB; exactly one `mfhd`, one `traf`, one `tfhd`, one `tfdt`, **one sample**, no base data offset (the checks `fragment_table` already makes); `mfhd` numbers must increase by one |
| `mdat` | the sample's AVCC bytes: at most `MAX_FRAME_BYTES` (8 MiB); the payload is the access unit with no parameter sets, as the recorder writes it |
| `wlnd` | size exactly 9 and code 1 to 5; **after it only EOF**: a trailing byte of any kind, a size other than 9 or a code outside 1 to 5 is a protocol failure |
| EOF without `wlnd` | `source_lost` (a connection abort, R9, or a crash) |
| buffering | the reader holds at most one box plus the chunk in hand; never the body |
| time | connect (TCP, TLS and response head together) at most the supervisor's `connect_timeout` (10 s); no byte for the supervisor's `idle_timeout` (10 s, `FrameTimeout`) reconnects |

**Mapping to core `Frame`** (the staging recorder is unchanged):

| `Frame` field | from |
|---|---|
| `data` | the `mdat` payload, byte for byte |
| `is_keyframe` | `FragmentEntry::first_sample_sync` (the `trun` sample flags) |
| `rtp_ts_90k` | the low 32 bits of the fragment's `tfdt` (90 kHz; `MediaClock` unwraps it, ADR 0005 section 2) |
| `arrival` | the injected `Clock` at the moment the last byte of the fragment arrived |
| `params` | `Some` on the first frame of every connection (parsed from the `avcC`); never again (a parameter change ends the epoch, so it arrives as a new connection with a new `moov`) |
| `discontinuity` | `true` on the first frame of every connection, and on any frame whose `tfdt` is not the previous `tfdt` plus the previous duration or whose `mfhd` is not the previous plus one (a conforming hub never produces either; it is a defence) |

- **Why every connection is a new session.** A reconnect to the same hub resumes at the current GOP's keyframe (ADR 0008 section 1), up to
  a GOP older than the last frame staging saw, and an epoch that restarted with the same parameters has an identical init segment and
  `tfdt` counting from 0, so a duplicate cannot be told from a fresh frame. The first frame is flagged, the staging recorder closes its
  segment and re-bases its clock (ADR 0005 section 2), and **staging recordings may repeat up to one GOP after each reconnect**. Accepted
  for a test instance.
- **Not a bit-exact copy of production's recording.** The live copy can lose frames production recorded (the tee drops under byte-budget
  pressure, ADR 0008 section 1), and a loss on production shows in staging as one long-duration frame (the hub spans the gap) rather than a
  flagged discontinuity. Staging proves the release works; it is not a second archive.

**3.6 Failures, reasons and retry.** One reason code per observed cause (ERR-6); the code is the only thing the camera state and the log
carry (no URL, no token, no address, SEC-6); the camera id may appear. `IngestError` gains one variant, `Restream(RestreamError)`, with
the `Copy` enum below (`#[non_exhaustive]`, one test per variant). `failure_kind` maps it as the last column. The supervisor's
`ConnectionPolicy::DEFAULT` applies unchanged: 2 s growing to 5 s, `Degraded` after 180 s of failures, background retries at the cap
afterwards, no fallback to a direct connection.

| observation | `RestreamError` | reason code | `FailureKind` |
|---|---|---|---|
| TCP connect refused or reset, no route | `Unreachable` | `restream_unreachable` | `Refused` |
| connect, TLS or response head not done in time | `ConnectTimeout` | `restream_unreachable` | `Timeout` |
| no byte for the idle timeout | `IdleTimeout` | `restream_source_lost` | `Timeout` |
| TLS: pinned leaf mismatch, bad signature | `PinMismatch` | `restream_pin_mismatch` | `Auth` (no request byte was sent) |
| token or pin file unreadable, wrong owner or mode, over the cap, malformed | `Secret` | `restream_config` | `Other` |
| `401`, or `wlnd` 4 (`auth`) | `Auth` | `restream_auth` | `Auth` |
| `403 transport_not_allowed` | `Class` | `restream_class` | `Auth` |
| `404` | `UnknownCamera` | `restream_camera_unknown` | `Protocol` |
| `422 codec_unsupported` or `b_frames_unsupported` | `Unsupported` | `restream_unsupported` | `Protocol` |
| `429` or `503` (caps, `use_ws`, `source_unavailable`) | `Busy` | `restream_busy` | `Refused` (the delay is at least `Retry-After`, at most 60 s) |
| `wlnd` 1 (`restarted`) or 2 (`lagged`) | `Restarted` | `restream_restarted` | `Other` |
| `wlnd` 3, or EOF without `wlnd` | `SourceLost` | `restream_source_lost` | `Other` |
| `wlnd` 5 (`shutdown`) | `UpstreamShutdown` | `restream_unreachable` | `Refused` |
| a box, order or bound rule of 3.5 broken; a `3xx`; a wrong header | `Protocol` | `restream_protocol` | `Protocol` |

**Production down.** Staging's cameras go `Backoff` and, after 180 s, `Degraded` with `restream_unreachable`; recording has gaps for
that time; staging's own health stays green (Decision 1). When production returns staging reconnects within the 5 s cap; the first frame is
flagged. A production promote or rollback (a restart of a few tens of seconds) stays under the budget: staging never shows `Degraded` for it.
**There is no automatic fallback to direct**: it would silently double the client count and hide the outage. `restream.direct` is a manual
per-camera switch.

### 4. Configuration of the restream (core config, owner: a core task, filed before #329; Downstream)

```toml
[service]
environment = "staging"

[restream]                        # the table is optional
upstream   = "https://10.254.0.2:8080"                      # production, on the restream network
token_file = "/run/secrets/wardenlens_restream_token"
pin_file   = "/run/secrets/wardenlens_restream_pin"
direct     = []                   # camera ids that connect to their camera themselves

[cameras]
allow_changes = false             # the default; `true` is refused in staging
lent = []                         # camera ids staging may change; each must also be in restream.direct
```

| key | default | rule (typed error each, names the key and the observed cause, no value echoed) |
|---|---|---|
| `restream.upstream` | unset | `https://<IP literal>:<port>`: IPv4, or IPv6 in brackets; an explicit port 1 to 65535; no path, query, fragment or userinfo; at most 64 bytes. The address must be loopback, RFC 1918, unique-local or link-local (the default `Local` list of ADR 0008 section 8): a public, CGNAT, unspecified or multicast address is refused **in every operating mode** |
| `restream.token_file`, `restream.pin_file` | unset | absolute canonical paths (the config path rules); `upstream`, `token_file` and `pin_file` are all set or all unset; the file rules of 3.3 and 3.4 apply when opened, not at config load |
| `restream.direct` | `[]` | at most 64 valid camera ids, no duplicates |
| `[restream]` with `service.environment = "production"` | refused | production never reads another instance (no loop, no inverted dependency) |
| `cameras.allow_changes = true` with `service.environment = "staging"` | refused | ADR 0012 section 11 defaults to `false` everywhere and production sets `true`; this ADR makes `true` **an error in staging**, so "never unless explicitly lent" cannot be undone by one key |
| `cameras.lent` id not in `restream.direct` | refused (staging) | a camera change needs a camera connection; a restreamed camera has none |

- **Which cameras use the restream.** In staging with a `[restream]` table, **every camera not in `restream.direct`** takes the restream
  for video, and **no driver of any kind is started for it**: no ONVIF PullPoint, Baichuan, Dahua or Tapo session, no discovery
  (ADR 0012 drivers, ADR 0007 native events). That is what makes "one client" true for events as well as video, and it is a second
  reason camera changes cannot happen: the seeded camera list carries no credential reference, so staging's vault holds no camera
  secret for a restreamed camera. Only a `direct` camera gets drivers, a credential entered by hand in staging's own vault, and the
  possibility of a change when it is also in `cameras.lent`. The Phase 2 native-event features are therefore exercised in staging
  only on `direct` cameras (open risk 4).
- **Staging without `[restream]`** (a lone instance, for example before the cut-over) treats every camera as direct and logs one warning
  naming the effect ("every camera connects directly"); it is not an error.
- **The camera ids must match** production's (the seed keeps them). An id production does not know gives `404`, `restream_camera_unknown`.
- **`GET /api/v1/cameras/{id}`** gains a `source` field (`"direct"` or `"restream"`) beside the existing connection state, whose
  degraded reason is one of the codes in 3.6 (ADR 0008 section 4 already points clients to that endpoint for causes). OpenAPI is
  regenerated by the task that adds it.
- **The environment** (`service.environment`, ADR 0009 section 6.4) drives, and nothing else is keyed on it except the rules in this
  section and ADR 0009 section 3.3's cookie name: the badge, the page title prefix `[STAGING] `, and the restream/`allow_changes` rules
  above. The badge is orange **with the text STAGING** (never colour alone) in the top bar of every page; the screenshot harness
  (ADR 0011) covers it at the five widths.

### 5. Placement of the code (amends ADR 0004 section 8)

| where | what | depends on |
|---|---|---|
| `core::mp4box::live` | `LiveBoxReader`, `LiveBox`, `LiveReadError` (one variant per refusal of 3.5), `avcc_param_sets` (SPS and PPS out of an `avcC`) | nothing new (extends `table.rs` helpers) |
| `core::restream` | `RestreamConfig`, `RestreamError`, the reason codes, the pure checks of Decision 4 (including the address-class check) | core only |
| `core::connection` | the `Upstream` and `UpstreamBody` ports: `fn open(&mut self, &UpstreamRequest) -> impl Future<Output = Result<Self::Body, RestreamError>> + Send`; `fn next_chunk(&mut self) -> impl Future<Output = Result<Option<Bytes>, RestreamError>> + Send` | core only |
| `ingest::restream` | `RestreamSource<U: Upstream, C: Clock>` implementing `StreamSource`; the `LiveBoxReader` to `Frame` mapping of 3.5; **no HTTP and no TLS here** | core only (unchanged rule) |
| **new crate `wardenlens-restream`** | the HTTPS adapter: implements `Upstream` with the hyper client, `wardenlens-tls` pinned connector, `fsutil` for the two files | core, `tls`, `fsutil`; third-party: `hyper`, `hyper-util`, `http-body-util`, `tokio`, `bytes`, all already in `Cargo.lock` |
| `cli` | wiring: builds one `RestreamSource` per restreamed camera, the staging `SubSessionControl` over it, refuses to start drivers for restreamed cameras | all |

The new crate does not depend on `ingest` (adapters never depend on each other; the port lives in core). It may depend on `tls` like the
vendor adapters (ADR 0016 section 3); it names no `rustls` or `tokio_rustls` item, so the `deny.toml` wrappers and the source scan need no
change. **No new third-party crate** (so no `cargo deny` change).

### 6. Authorisation and isolation summary

| asset | production | staging |
|---|---|---|
| users, sessions, CSRF key | own `index.db` | own `index.db`, created empty (`wardenlens user create`); never copied |
| API tokens | own | own; plus **one viewer token minted on production** for the restream |
| vault key and vault | own | own, different key; holds no camera credential for a restreamed camera |
| TLS key | own | own |
| camera credentials | in production's vault | none unless the camera is `direct` |
| camera changes | allowed after admin approval (`allow_changes = true`, ADR 0012 section 9) | `allow_changes` cannot be `true`; only `lent` cameras, which must be `direct` |
| write access to the other's data | none | none (the isolation rule of Decision 2) |

**Seeding (Q5).** A `wardenlens cameras export` and `import` pair (camera list as JSON: id, display name, stream roles, vendor and model
catalogue ids; **no address-bound secrets, no credential reference, no user data**) is the only supported seed. Copying either database
file is forbidden by the runbook. The export lives in a task of its own (Downstream); until it exists staging cameras are created with the
existing import or by hand.

### 7. Staging storage (amends ADR 0005 sections 6 and 8)

New keys, validated by pure core code (SEC-2), all refused with a typed error naming the keys:

| key | default | bounds | rule |
|---|---|---|---|
| `storage.archive_root` | required **today**; now **optional** | as today | absent means **no archive tier**, a permanent choice: the status is `archive: "disabled"` (not `archive_unavailable`, no alert, no marker probe, no `rslave` mount) |
| `storage.hot_max_bytes` | unset | 1 GiB to 8 TiB | the most video the **hot** tier keeps |
| `storage.hot_retention_secs` | unset | 3600 to 2 592 000 (30 days) | the oldest video the hot tier keeps |

- `hot_max_bytes` and `hot_retention_secs` are **refused when `archive_root` is set**: their interplay with archive eviction is the Phase 2
  "retention by event and age" of ADR 0005 section 6 and is not decided here. `storage.hot_max_age`, `storage.archive_min_free_percent` set
  with no archive are refused too (they would be silently ignored).
- **Planner order**, one extra step each in the pure `core::storage::plan` (ADR 0005 section 6): (1) the floor and reserve rules as
  today, which always win; (2) delete every hot segment with `ended_at_ms < now - hot_retention_secs`, oldest first; (3) while the indexed
  hot bytes exceed `hot_max_bytes`, delete oldest first until they are at most `hot_max_bytes - 1 %` of it (the 1 pp headroom idea of the
  floor, so the loop does not delete one segment per tick). All deletes use the ADR 0005 section 7 protocol and count toward
  `max_actions_per_tick` after the floor actions, as the row cap does. The counted bytes are the closed segments the index holds. **The
  cap is retention, not a hard disk limit**: the hard limit is still the floor. The overshoot is bounded by the recording rate times (one
  30 s tick plus the 120 s hard segment maximum, ADR 0005 section 2), about 360 MB at the reference rate, under 1 % of 50 GB.
- **Staging values:** `hot_max_bytes = 50000000000`, `hot_retention_secs = 86400`, `hot_min_free_percent = 30`. At the reference
  recording rate 50 GB is about 5.9 h (50 / 205.09 days), so the cap binds before the 24 h age unless staging records fewer cameras or
  lower rates; both limits stay because the plan states both.
- **The floor is higher in staging than in production (30 against 25).** Both instances plan against the **same** SSD, so if the volume
  drops under a floor, staging, with the higher floor, deletes its own video first and production's video is kept. The operator's
  check at deploy time: `capacity x floor + production hot peak + hot_max_bytes + foreign data <= capacity`. At the ADR 0005 section 10
  numbers: 233 GB + 102.5 GB (12 h) + 50 GB = 385.5 GB against 932 GB.
- Each instance has its own hot root and takes its own `flock` on `<hot_root>/.wardenlens.lock` (ADR 0005 section 8), so two instances
  on different roots do not collide.

### 8. Image tags, promotion and rollback

- **One image, retagged, never rebuilt.** CI or the owner builds `wardenlens:main-<sha12>` (`docker build --target runtime`), it
  runs in staging, and promotion is `docker tag wardenlens:main-<sha12> wardenlens:vX.Y.Z`: production runs the **exact image staging
  tested**. The ADR does not choose a registry (CI auto-deploy and the registry are human work, Phase 3).
- **State.** `.env` of production holds `WARDENLENS_TAG` (running) and `WARDENLENS_TAG_PREVIOUS`; `.env.staging` holds `WARDENLENS_TAG`.
- **Promote** (`scripts/promote vX.Y.Z`, #329): (1) the tag matches the production pattern and the image exists locally; (2) stop
  production (`stop_grace_period` 15 s), a recording gap of tens of seconds (staging does not go `Degraded`, 3.6); (3) **snapshot the
  state**: copy `index.db` (with its `-wal` and `-shm`) and `vault.db` to `<state>/../state-snapshots/<tag>/`, directory mode 0700,
  owned by the service uid, **the last two kept**, excluded from backups like the key (ADR 0006 section 6: the snapshot holds the vault);
  (4) write `.env` atomically with the previous tag moved to `WARDENLENS_TAG_PREVIOUS`; (5) `docker compose up -d --no-build --wait
  --wait-timeout 120`. Exit non-zero if not healthy in 120 s; **no automatic rollback** (a human decides).
- **Rollback** (`scripts/rollback`, one command): (1) refuse without `WARDENLENS_TAG_PREVIOUS` or without that image; (2) stop
  production; (3) swap the two variables; (4) start. **If the older image refuses the index** (ADR 0005 section 5 migrations are forward
  only and a newer `user_version` is refused as `SchemaTooNew`, never downgraded), the command restores the snapshot of the promotion and
  starts again once. Recordings are never touched: files are the truth and the reconciliation walk adopts what the restored index
  lacks (ADR 0005 section 9). **The cost, printed by the command:** rows written since the promotion (sessions, events, and **any token
  revoked since**) are gone with the index copy, so the operator re-runs `wardenlens token revoke` for tokens revoked in that window.
- **Staging is disposable.** `scripts/staging-reset` stops staging and deletes only its own recordings and state; it resolves real
  paths and refuses any path not strictly inside `/srv/wardenlens-staging/` (component comparison, as in Decision 2).

### 9. What the tooling test (#329) asserts, as a list

`docker compose -f <file> config` (no daemon) succeeds for both files; the staging file mounts nothing under `/srv/wardenlens` or
`/etc/wardenlens` (component comparison) and no archive; neither file has a `latest` or `local` tag or a default for `WARDENLENS_TAG`;
the project names, ports (`443` and `8443` on `${WARDENLENS_LAN_ADDR}`), the `restream` network (`external`, one fixed address each),
`mem_limit` and `oom_score_adj` match the tables above; the hardening keys of Decision 1 are identical in both files; the staging file
publishes no port other than `8443`; the staging file requests no GPU device.

## Measurements

One measurement supports the decision that the restream path needs no batching, thread or copy-avoidance work: **how expensive it is to
turn one live fragment back into an access unit, and whether the round trip is lossless**. The ADR 0008 one-fragment-per-access-unit
format (108 bytes of overhead per frame) is the input; the tool is the in-tree `core::mp4box::fragment_table`, which the streaming reader
reuses.

- **Setup.** A throwaway crate in a `mktemp -d` directory under the session scratchpad, depending on `wardenlens-core` and
  `wardenlens-mp4` by path, built with `CARGO_TARGET_DIR=<that dir>/target cargo run --release --offline` (no download; `cargo 1.100.0`,
  Intel Core i5-4690K 3.5 GHz, 4 cores, 2026-12-05). The directory was removed afterwards. Source: Appendix A.
- **Data.** 100 000 synthetic AVCC access units from an xorshift generator (no video, no camera): a keyframe every 50 frames of 48 KiB,
  other frames 4 to 16 KiB, 1100 MB in all. Muxed with `Fragment::write` (one sample per fragment, 3600 ticks apart); demuxed by walking
  `init segment + one fragment` with `fragment_table` and slicing the `mdat` payload (an upper bound: the streaming reader parses the
  init once, and this loop also copies init and fragment into one buffer every time).

| result | value |
|---|---|
| init segment | 669 bytes |
| wire overhead | 0.98 % over the payload (1111 MB against 1100 MB) |
| mux | 534 ms, 5 345 ns per frame |
| demux | 222 ms, **2 218 ns per frame**, 4 965 MB/s of payload |
| access units byte-identical to the input | **100 000 of 100 000** |
| sync flag equal to the input | 100 000 of 100 000 |
| `tfdt`, duration and sample count as written | 100 000 of 100 000 |
| `avcC` payload recovered | 22 bytes (SPS 7 + PPS 4 + 11 of structure) |

**What it shows.** At 30 fps a camera costs about 67 microseconds of demux per second, 0.007 % of one core; the reference five-camera
site would use under 0.04 %. The format round-trips exactly, so the staging recorder can run unchanged on the recovered frames. **What it
does not show:** TLS, HTTP framing and a real socket were not measured; the `LiveBoxReader` was not written (the loop above is the
estimate of its parsing cost); real encoder output (B-frame-free H.264 with SEI and AUD NAL units) was not used. The bandwidth is the
recording rate: at the reference rate 18.89 Mbit/s for five main streams across the internal bridge.

## Consequences

- Cameras keep **one Wardenlens client** after AgentDVR stops: production's main RTSP session (plus its on-demand sub session when
  something needs it, ADR 0008 risk 1, plus the vendor event drivers). **Staging adds none** for a restreamed camera. Staging may
  therefore run even before the cut-over. ADR 0002 "Consequences" gets a back-reference line.
- Production pays one live slot, one connection permit and the viewer-token read surface per staging stream (3.4).
- Staging's recording is a copy of the live path: repeated GOPs after reconnects, no bit-exact guarantee (3.5). It tests the release; it
  is not a backup.
- The storage planner gains an optional archive and two deletion rules. They are unused in production (refused together with an
  archive), so production behaviour does not change.
- Compose is duplicated by design: two files, a tooling test comparing the hardening keys, and no override magic.
- The current compose project is renamed; the live deployment migrates by the owner (Owner actions).
- Rollback restores the index snapshot when the older image refuses the newer schema, at a stated cost (Decision 8).
- A restreamed camera in staging runs no driver, so driver features are only exercised on `direct` cameras (open risk 4).

## Open risks

1. **The viewer token is read-wide** (3.4). A compromised staging can read production's cameras, recordings and events. Follow-up F1:
   a token scope narrower than a role (live of named cameras), which ADR 0009 does not have.
2. **One token means at most `live.max_streams_per_principal` (16) staging streams.** A site with more restreamed streams needs
   several tokens and a list in the config; not in v1.
3. **No measurement of TLS, h1 framing or a real reconnect storm** was made (Measurements). The 180 s budget and the 5 s retry cap are
   the supervisor's existing, measured-in-test values; a production restart under the restream is the acceptance test of #328.
4. **Staging exercises no driver on restreamed cameras** (4). Event features (ADR 0007) are tested in staging only on `direct` cameras
   and then add the camera sessions this ADR avoided. A staging-side event source from analysis (Phase 3) is the real answer.
5. **A rotated production certificate breaks staging until the deploy hook copies it** (`restream_pin_mismatch`, retried; recovers by
   itself after the copy). The operator calendar is the same as for expiry (ADR 0009 open risk 3).
6. **Rollback loses token revocations made after the promotion** when it restores the snapshot (Decision 8). The command prints it; a
   revocation list outside the index would remove the risk and is not proposed here.
7. **Both instances share one SSD** and, in Phase 3, one GPU. The floors (Decision 7) keep staging deleting first; GPU sharing needs
   its own decision and measurement (out of scope, ticket).
8. **Staging's drift from production is not detected by the tooling test beyond the listed keys.** A new hardening key added to
   production's file but not staging's is caught only if the list in Decision 1 is extended; the test lists keys explicitly rather than
   diffing the files, so it never fails for an intended difference.
9. **`restream.upstream` must be an IP literal** (no DNS) so the ADR 0014 choke point and the pinned connector have nothing to resolve.
   Docker's embedded DNS name for production would work for a human and not for this client; changing production's fixed address means
   changing staging's config.

## Constraints on other ADRs and tickets

- **ADR 0014 (#345, operating modes, egress choke point).** The inventory needs one row: *staging restream from production*,
  **minimum mode `privacy`**, peer classes **loopback, RFC 1918, unique-local and link-local only** (enforced at config load by
  `restream.upstream`, in every mode), owner crate `wardenlens-restream` (ticket #328). The choke point's `Connector` port must be usable
  with a vetted IP literal and no DNS. If it is not in the tree when #328 lands, #328 connects through the plain `TcpStream` after the
  config-time class check and a follow-up replaces that line with the connector (the row is then true by config check alone).
- **ADR 0015 (#372, Tailscale).** Staging (`:8443`) is LAN-only and is not exposed by `tailscale serve` unless the owner adds it; the
  bind-rules table need not carry a staging row.
- **ADR 0012 (#278, on its branch).** Two additions to section 9.1 and 11: `cameras.allow_changes = true` is a config error when
  `service.environment = "staging"`, and every `cameras.lent` id must be in `restream.direct`. Neither changes production.
- **ADR 0009.** No change; section 3.3 already cites this ADR for the cookie name. A line in its header records that this ADR consumes
  sections 3.3, 6.4 and 8.
- **ADR 0008.** No change to the endpoint. The restream row of its Downstream table is now specified by this ADR (3.2 to 3.6); the
  `wlnd` handling there is the one used here.

## Owner actions

None is needed for the ADR. Before the first staging instance runs (for tickets #329 and #330, nothing here is executed by an agent):

1. **Take the live deployment down under its old project name** (`docker compose -p wardenlens down`) before the renamed
   `wardenlens-prod` project starts, and migrate it to TLS as ADR 0009 section 8.8 already requires (this ADR adds no new migration).
2. **Create the restream network once:** `docker network create --internal --subnet <an unused RFC 1918 /29> wardenlens-restream`, and
   put two addresses from it in the two env files.
3. **Create the staging directories** (`/srv/wardenlens-staging/{recordings,state}`, `/etc/wardenlens-staging/{key,tls}`) owned by the
   service uid with the modes of `docs/deploy.md`; generate staging's own vault key and TLS pair (ADR 0009 Appendix A recipe, same CA,
   same SAN names).
4. **Mint the restream token on production** (`wardenlens token create --name <label> --role viewer`), write it to the staging
   token file with mode 0400, and copy production's certificate to `production-leaf.pem`; re-copy after every certificate renewal.
5. **Approve the ADR 0005 amendment** (optional archive, `hot_max_bytes`, `hot_retention_secs`) and the two ADR 0012 additions above.
6. **Decide the registry and the build trigger** for the staging image (human CI work, Phase 3); until then the owner builds locally.

## Downstream tasks

(Proposed; numbers are assigned when the tickets are created. Each carries "Amended by ADR 0013".)

| task | what this ADR fixes for it |
|---|---|
| core: `[restream]` config, `RestreamError`, reason codes, `Upstream` port, the address-class check, `allow_changes` and `lent` rules (**filed before #329**) | Decision 4 and 5 tables; one test and one mutation-check per refusal; production refuses `[restream]` |
| core: `LiveBoxReader`, `avcc_param_sets` | 3.5 table; a refusal test per size (0, 1, 2 to 7, over the bound), order violation, second `moov`, `wlnd` size and code, trailing byte after `wlnd`; proptest: arbitrary bytes never panic and buffering stays under one box |
| ingest: **restream source (#328)** | `RestreamSource` as in 3.5 and 3.6; the three obligations of ADR 0016 section 4a at restream level; a 401 maps to `Auth`; a dropped connection reconnects with the supervisor's `Backoff`; SPS change on reconnect delivers `params` with `discontinuity`; no real clock, sleep or network in tests (TEST-5) |
| restream: HTTPS adapter crate | 3.2 and 3.3: request shape, header and size checks, the file reads at every attempt (owner, symlink, size), IP-literal only, no redirect, no proxy; a fake peer counts bytes (a pin mismatch sends none) |
| core + index: optional archive, `hot_max_bytes`, `hot_retention_secs` | Decision 7; planner order; one test per rule including "the floor wins", the overshoot bound, refusal with an archive; status `archive: "disabled"` |
| cli: camera export and import | Decision 6; no credential reference, no user data; round trip test |
| cli: wiring | one source per restreamed camera; no driver, discovery or vendor session for it; staging `SubSessionControl` over the restream |
| api + ui: environment badge, `source` field | Decision 4 last bullets; the screenshot harness covers the badge at 360, 768, 1280, 1920 and 2560 px |
| deploy (#329) | Decisions 1, 2, 8, 9; `compose.yaml` and `compose.staging.yaml`, `docker/env.example` and `docker/env.staging.example`, `docs/deploy.md` (promotion, rollback, staging reset), `scripts/promote`, `scripts/rollback`, `scripts/staging-reset`, the tooling test; shellcheck as CI runs it |
| human: on-host run (#330) | Owner actions 1 to 4 |

## Proposed follow-ups

F1 token scope narrower than a role (open risk 1); F2 `wardenlens token create --secret-file <path>` that writes the plaintext to a new
0600 file and never prints it (so Owner action 4 and #329's command avoid terminal output); F3 several restream tokens (open risk 2).

## Appendix A: measurement program (synthetic data only)

`Cargo.toml` of the scratch crate: package `m279`, edition 2024, dependencies `wardenlens-core` and `wardenlens-mp4` by `path` into
the worktree, an empty `[workspace]`. `src/main.rs`:

```rust
use std::time::Instant;
use wardenlens_core::mp4box::{fragment_table, SliceSource};
use wardenlens_mp4::{init_segment, Fragment, H264Params, Sample};

fn main() {
    let sps = [0x67u8, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
    let pps = [0x68u8, 0xce, 0x3c, 0x80];
    let params = H264Params::new(&sps, &pps).unwrap();
    let init_bytes = init_segment(&params).unwrap().bytes().to_vec();
    let mut x: u64 = 0x9e3779b97f4a7c15;
    let mut next = move || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x };
    let n = 100_000usize;
    let mut aus: Vec<(Vec<u8>, bool)> = Vec::with_capacity(n);
    let mut total = 0usize;
    for i in 0..n {
        let key = i % 50 == 0;
        let len = if key { 48 * 1024 } else { 4 * 1024 + (next() as usize % (12 * 1024)) };
        let mut d = Vec::with_capacity(len + 4);
        d.extend_from_slice(&u32::try_from(len).unwrap().to_be_bytes());
        d.push(if key { 0x65 } else { 0x41 });
        for _ in 1..len { d.push(next() as u8); }
        total += d.len();
        aus.push((d, key));
    }
    let mut frags: Vec<Vec<u8>> = Vec::with_capacity(n);
    for (i, (d, key)) in aus.iter().enumerate() {
        let mut out = Vec::with_capacity(d.len() + 200);
        Fragment::write(u32::try_from(i + 1).unwrap(), (i as u64) * 3600,
            &[Sample { data: d, duration: 3600, is_sync: *key }], &mut out).unwrap();
        frags.push(out);
    }
    let mut buf: Vec<u8> = Vec::new();
    let (mut ok, mut sync_ok, mut ts_ok) = (0usize, 0usize, 0usize);
    let t = Instant::now();
    for (i, f) in frags.iter().enumerate() {
        buf.clear(); buf.extend_from_slice(&init_bytes); buf.extend_from_slice(f);
        let table = fragment_table(&mut SliceSource(&buf), None).unwrap();
        let e = table.fragments[0];
        let start = usize::try_from(e.offset + e.moof_len + 8).unwrap();
        let end = usize::try_from(e.offset + e.moof_len + e.mdat_len).unwrap();
        if &buf[start..end] == aus[i].0.as_slice() { ok += 1; }
        if e.first_sample_sync == aus[i].1 { sync_ok += 1; }
        if e.tfdt == (i as u64) * 3600 && e.duration_ticks == 3600 && e.sample_count == 1 { ts_ok += 1; }
    }
    println!("demux {:?} total, {:.0} ns/frame; identical {ok}/{n}, sync {sync_ok}/{n}, tfdt {ts_ok}/{n}; payload {total} B",
        t.elapsed(), t.elapsed().as_nanos() as f64 / n as f64);
}
```

(The run that produced the table also timed the mux loop and counted the wire bytes; the lines are omitted here to keep the program
short. The numbers are the table's.)
