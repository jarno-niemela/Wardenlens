# 0013. Production and staging deployment, and the staging restream

- Status: proposed
- Date: 2026-12-05
- Ticket: #279 (epic #17)
- Amended by #559 (2026-12-07): Decision 8 (promote's pending marker and the first promote; `state snapshot` holds the `index.db` `flock` and runs the holder check; the holder check is a `/proc` scan by the `state` subcommand that identifies files by `(st_dev, st_ino)`, host only, no `sudo`, no `fuser`; `state diff` and restore agree on one digest and both run with the newer image; the vault lock path; `state prune` by timestamp, without locks). Every other rule stands. Round 4 adds the marker consistency rule while a rollback is pending, the completed-rollback final write, `state verify-state`, `state open-check`, `state recover`, `state prune --sweep-only`, snapshot hygiene, and the diff's private vault copy and false-positive rules. The change note is at the end of Decision 8.
- Amends: ADR 0002 "Consequences" (what the camera-side client count is after cut-over), ADR 0004 section 8 (one new adapter crate,
  `restream`, and the `tls` row of the crate map), ADR 0005 sections 6, 8 and 11 (an optional archive, a byte cap and an age limit on the
  hot tier, both only without an archive; `fsutil` gains the dependent `restream`), **ADR 0016 section 3, ruling R2** (the dependents of
  `wardenlens-tls` gain `wardenlens-restream`, pinned connector only, no new verifier code; **approved by the owner on 2026-12-06**).
  Builds on ADR 0008 (the live endpoint staging reads, sections 1, 4, 6, 7, 8), ADR 0009 (TLS, tokens, roles, cookie names, section 3.3 and
  section 8), ADR 0016 (the TLS provider and the pinned connector, section 4a) and ADR 0012 (`cameras.allow_changes`, `cameras.lent`,
  section 11; on the #278 branch, not merged when this was written). ADR 0014 (operating modes, #345) and ADR 0015 (Tailscale, #372) are
  not merged: the constraints this ADR puts on them are in "Constraints on other ADRs".
- ADR number: 0013 is the number the ticket title reserves. `origin/main` holds 0000 to 0011 and 0016; 0012 is on the open #278 branch
  (`docs/278-adr-vendor-drivers`); #345 (ADR 0014) and #372 (ADR 0015) are open spikes. No number clashes.

Cameras are never named (ARCH-7). Rates come from ADR 0005 section 10 by reference. Examples use `*.example` names and RFC 1918 example
addresses where the address class matters (a TEST-NET address is not `Local` in ADR 0008 section 8, so it would be a wrong example).
Facts about the code are from the tree at `origin/main` f049aaf, read on 2026-12-05 (revised in rounds 2 to 5, 2026-12-06 and 2026-12-07; the amendment of #559 re-read its code facts at `origin/main` aac76e6 on 2026-12-07 (round 2)). **Nothing was installed or downloaded, no docker command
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

1. **Two standalone files in two project directories** (`compose.yaml` and `.env` at the repository root for production, `deploy/staging/compose.yaml` and `deploy/staging/.env` for staging), each with its own `name:`. Chosen.
2. **One file with profiles.** Rejected: one `.env` serves both (and a second file in the same directory would silently read the production `.env`, which compose loads from the project directory), `docker compose up` without `--profile` starts neither or both, and a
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
| file | `compose.yaml` (repository root) | `deploy/staging/compose.yaml` (**its own project directory**) |
| `name:` and `-p` | `wardenlens-prod` | `wardenlens-staging` |
| env file | `.env` (root) | `deploy/staging/.env` (both git-ignored and `.dockerignore`d); the staging project directory is `deploy/staging/`, so compose loads **that** `.env` and never the root one, and every staging call also passes `--env-file deploy/staging/.env` explicitly |
| image | `wardenlens:${WARDENLENS_TAG:?}` | `wardenlens:${WARDENLENS_STAGING_TAG:?}` |
| `build:` | none | none |
| published port | `${WARDENLENS_LAN_ADDR:-127.0.0.1}:443` to container `8080` | `${WARDENLENS_STAGING_LAN_ADDR:?}:8443` to container `8080` |
| GPU | `deploy.resources.reservations.devices` (all, as today) | **none** (Phase 1 and 2 code does not use the GPU; sharing with a VRAM cap is Phase 3) |
| `mem_limit`, `memswap_limit` | none (as today) | `4g`, `4g` (derivation in Decision 1, last bullet) |
| `cpus`, `pids_limit` | none | `2.0`, `512` |
| `oom_score_adj` | `0` | `500` (a host OOM kills staging first) |
| `user` | `${WARDENLENS_UID:-10001}:${WARDENLENS_GID:-10001}` | `${WARDENLENS_STAGING_UID:?}:${WARDENLENS_STAGING_GID:?}`, **`10002:10002`** in `deploy/staging/.env` (a different uid and gid; #329 asserts the resolved values differ) |
| `restart`, `stop_grace_period`, `read_only`, `cap_drop`, `security_opt`, `tmpfs`, `ulimits`, `logging`, `healthcheck` | as the current `compose.yaml` | **identical** (a tooling test compares the two files on exactly this list) |

- **No `:latest`, no `:local`, no default for the tag**: `${WARDENLENS_TAG:?set WARDENLENS_TAG}` (production), `${WARDENLENS_STAGING_TAG:?...}` (staging). A production tag matches
  `^v[0-9]+\.[0-9]+\.[0-9]+$`, a staging tag `^main-[0-9a-f]{12}$` (12 hex digits of the commit); compose cannot check this, the promote
  script does (Decision 8).
- **Staging cannot inherit production's environment (round 3).** Compose reads `.env` from the **project directory** and interpolates by
  variable name. Two files in one directory sharing names (`WARDENLENS_UID`, `WARDENLENS_TAG`, the path variables) would let a staging
  call that omits its env file silently take production's uid, tag and paths. Therefore (1) staging lives in **its own project
  directory** `deploy/staging/` with its own `.env`; (2) **every variable in the staging file has a staging-specific name**
  (`WARDENLENS_STAGING_UID`, `_GID`, `_TAG`, `_IMAGE_ID`, `_LAN_ADDR`, `_HOT_HOST`, `_STATE_HOST`, `_CONFIG_HOST`, `_KEY_FILE_HOST`,
  `_TLS_CERT_HOST`, `_TLS_KEY_HOST`, `_TOKEN_DIR_HOST`, `_PIN_DIR_HOST`, `_RESTREAM_IP`) and is written `${VAR:?set VAR}` **with no
  default**; (3) **nothing in the staging file names a production variable**; the production file keeps today's names and defaults.
  **#329 tests it:** `docker compose -f deploy/staging/compose.yaml config` run from the repository root with a production `.env`
  present and **no** staging env **fails**, and with `--env-file deploy/staging/.env` it resolves `user` to `10002:10002`, a project
  name `wardenlens-staging` and no path under the production roots. The scripts always pass `-p wardenlens-staging`, `-f` and
  `--env-file`, and refuse to run without them (the file's `name:` is a second line of defence).
- The current `name: wardenlens` project becomes `wardenlens-prod`. There are no named volumes (all bind mounts), so the rename moves no
  data; the live deployment must be taken down under its old project name first (Owner actions).
- Production gains the two TLS secrets (`wardenlens_tls_cert`, `wardenlens_tls_key`) that `docs/config.docker.toml` already names and ADR 0009
  section 8.8 requires; both projects get them from their own files.
- **The healthcheck is the container's own** (`wardenlens health`, ADR 0016 section 4a). It must **never** depend on the restream:
  production down means degraded cameras in staging, not an unhealthy staging container in a restart loop.
- **`mem_limit` for staging (derived with the worst-case terms).** ADR 0008 section 7: `M <= H x (W + T) + S x P`, `W = T = 24 MiB`.
  Staging's config sets **`live.max_streams = 4`** (it has few viewers; the key is in the example config), so `S <= 4` and `P_h2` = 40 MiB:
  160 MiB. Hubs: at most 16 main hubs plus at most 4 on-demand sub hubs, `H <= 20`: 960 MiB. **The supervisor channel is the large term:
  its default is 64 frames per camera and each may be `MAX_FRAME_BYTES` (8 MiB), 512 MiB per camera, 8 GiB for 16 cameras.** `cli`
  therefore sets `channel_capacity = 16` for restream sources (about half a second at 30 fps; the recorder drains it immediately):
  16 x 8 MiB x 16 cameras = **2 GiB worst case**. The restream reader holds one box per stream, 8 MiB x 16 = 128 MiB. **Direct cameras** (`restream.direct`, up to 64 ids but never more
  than the 16 cameras the bound covers) have the same supervisor channel, so `cli` sets `channel_capacity = 16` for **every** staging
  camera, direct or not (the default 64 would be 512 MiB each); a direct camera has no restream reader, so the bound above holds for
  any mix of restreamed and direct cameras and a staging with more than 16 cameras is refused at start-up. The process,
  SQLite cache and the recorder's open segments about 300 MiB. Sum of the worst cases: 160 + 960 + 2048 + 128 + 300 = **3 596 MiB
  (3.5 GiB)**, under `4g`. Typical use is a small fraction. An OOM kill of staging shows as a restart and is the signal to lower the
  camera count or raise the limit, never to remove it.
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
| TLS pair | `/etc/wardenlens/tls/{cert,key}.pem` | `/etc/wardenlens-staging/tls/{cert,key}.pem` (own key; **SANs only staging's own host name**, never production's) |
| restream token | none | `/etc/wardenlens-staging/restream-token/token` (a **directory** mount, see below) |
| restream pin | none | `/etc/wardenlens-staging/restream-pin/production-leaf.pem` (a **copy** of production's certificate; a **directory** mount) |
| service uid:gid | `10001:10001` (from `.env`, as today) | `10002:10002` (`WARDENLENS_STAGING_UID`, `_GID`) |
| in-container paths | as `docs/config.docker.toml` | same mount points, so one image and one config shape |
| in-container API port | `8080` (TLS) | `8080` (TLS) |
| browser origin | `https://nvr.example` (port 443 implied) | `https://nvr-staging.example:8443` (**its own host name**, own DNS or hosts entry for the same LAN address) |
| `allowed_origins` | `["https://nvr.example"]` | `["https://nvr-staging.example:8443"]` and nothing else |

- **The isolation rule (tooling-testable, #329).** The rule is over **every host source** in the staging file, after interpolation with
  `deploy/staging/.env`: each `volumes` bind `source`, each `secrets.*.file`, each `env_file`, and any other host path. The rule is an
  **allowlist**, not a list of forbidden roots: **every** host source must equal or lie under `/srv/wardenlens-staging` or
  `/etc/wardenlens-staging` **by path component** (anything else fails: production's roots, `/srv`, `/`, `/var/run/docker.sock`, a
  home directory, an archive path). A string-prefix test is wrong: `/srv/wardenlens-staging` starts with `/srv/wardenlens`. The test
  splits on `/`, compares components, and has a case with exactly this pair, and rows for `/srv`, `/` and `/var/run/docker.sock` (each
  must fail), plus `/srv/wardenlens-staging/../wardenlens` (a `..` component is refused). Production mounts nothing under the staging roots. Production's certificate reaches staging only as the copy above (a public
  file; staging mounts nothing from production's directories); the operator's deploy hook copies it after every rotation.
- **Own host name, own certificate (round 2; owner-level security finding).** Cookies are scoped by host, not port (ADR 0009 risk 8).
  With production and staging on one host name, the browser sends production's `__Host-wl_session` (admin) to staging's port, so
  staging's code, logs and traces would see a production admin session, and a staging certificate with production's SANs would let the
  staging key impersonate production. Therefore staging has **its own host name** (example `nvr-staging.example`, resolving to the same
  LAN address), its own certificate whose SANs are **only staging's** names, and `allowed_origins` of that origin only. The browser
  never attaches a production cookie to `nvr-staging.example`. **The staging name must not be a subdomain of production's name** (`nvr-staging.example`, not `staging.nvr.example`): a page on a subdomain can set a cookie with `Domain=<parent>` that the browser then sends to production (open risk 1). HSTS is per host name, so the two are no longer pinned together either.
  **Runbook and tooling check (#329):** the SAN sets of the two certificates must not overlap (extracted with `openssl x509 -ext
  subjectAltName` on the files, compared as sets of lower-cased names and addresses; **a wildcard SAN in either certificate is refused**, so that `*.example` can never match the other instance's name, and a name that equals or is a subdomain of another's is reported as an overlap), and `allowed_origins` of each config must contain
  only origins of that instance's own names. The cookie name of ADR 0009 section 3.3 stays as a second layer.
  **What stops a compromised staging page from acting on production (stated):** the two names **may be one site (whenever both share a
  registrable domain)**, so `SameSite` is **not relied on** to separate them (a request between them may be same-site). The barrier is production's **`Origin` check and
  the CSRF header** (ADR 0009 section 4): a staging page has neither an allowed `Origin` nor production's CSRF value, and the
  separate host name keeps production's cookies off staging in the first place.
- **Ports.** Published by Docker on `${WARDENLENS_LAN_ADDR}` for production (default `127.0.0.1`) and `${WARDENLENS_STAGING_LAN_ADDR}` for staging (no default); never `0.0.0.0` by default, as today. The container
  keeps the wildcard bind and `api.allow_unspecified_bind = true` (ADR 0004 section 9 as amended; ADR 0015 owns whether that survives).
  Because the WebSocket `Origin` comparison includes the effective port (ADR 0009 section 4.2), staging's `allowed_origins` names `:8443`.
- **Staging is LAN-only.** It is not part of the remote-access setup (no `tailscale serve` mapping, no forwarded port) unless the owner
  adds one by hand; ADR 0015 should list it as not exposed.
- **One secret, one owner, a separate uid.** Staging's vault key, TLS key and restream token are separate files with the ADR 0006 /
  ADR 0009 section 8.3 rules (regular file, owned by **staging's** uid `10002`, no group or other bits). A different uid means a
  compromised staging container cannot read production's state or keys even if a mount were wrong.
- **Secrets are mounted as directories where they are re-read.** The token and the pin are re-read at every connection attempt (3.3,
  3.4). A single-file bind mount keeps pointing at the old inode after the file is replaced by a rename (how `install` and most deploy
  hooks write), so the running container would never see the new content. Staging therefore bind-mounts the **directories**
  `restream-token/` and `restream-pin/` read-only and the config names the file inside. A replaced file is then seen on the next attempt
  with no container recreation. (The vault key and TLS pair are not re-read this way; ADR 0006 section 6 and ADR 0009 section 8.6
  govern them, including the recreate after a key rotation.)

### 3. The restream: what staging reads, and from where

**3.1 Topology.** Both projects join one external network, created once by the owner:
`docker network create --internal --subnet <rfc1918-/29> wardenlens-restream`. Both files declare it `external: true` and give their
service a fixed address on it (production `ipv4_address: ${WARDENLENS_RESTREAM_IP:?}`, staging `${WARDENLENS_STAGING_RESTREAM_IP:?}`); each also keeps its
own default network for the published port (a published port does not work on an internal network). **The subnet must be inside the
`Local` class of ADR 0008 section 8** (RFC 1918 by default). Otherwise production answers `403 transport_not_allowed` and staging reports
`restream_class` (3.6). Production sees the peer as the staging address on this network, class `Local`. **The network is a host fixture, like the archive disk**:
production does not create it and, like staging, declares it `external: true`, so production's `up` fails loudly if it is missing; every
sanctioned script (`scripts/promote`, `rollback`, `staging-up`) first runs `scripts/net-ensure`, which creates it **idempotently** (inspect,
then create with the fixed subnet) before any `up`, and the runbook says never to run a bare `docker compose up`. So production does not depend on
staging, either instance can be started first through the scripts, and the failure of a hand-typed `up` is a clear compose error.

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
`restream.pin_file`**, read through `wardenlens-fsutil` by the certificate loader of ADR 0009 section 8.3 (owner, no final-component
symlink, one opened descriptor, 64 KiB and 4-certificate caps). That loader is built by the TLS-listener tasks (#287, #295) on
`open_regular_nofollow` and is **not in the tree yet**; the restream adapter reuses it, and `wardenlens-restream` therefore becomes a
dependent of `fsutil` (ADR 0005 section 11, amended above). The file is read **at every connection attempt** from a directory mount (Decision
2), so a rotated production certificate needs only the deploy hook's copy, with no staging restart and no container recreation.
**Dependency ruling (owner, 2026-12-06):** ADR 0016 section 3, ruling R2, is extended so `wardenlens-restream` may depend on
`wardenlens-tls` (the pinned connector and its opaque types only; it names no `rustls` item). The amendment is written into ADR 0016
and ADR 0004 section 8. `wardenlens-tls` exposes the existing `pinned_probe_connector` for this; #328 may add the neutral name
`pinned_leaf_connector` and keep the old one as a one-line wrapper. **No new verifier code is written**, so no new BadSignature surface;
#328 repeats ADR 0016 section 4a obligations 1 to 3 at the restream level (accepts the configured leaf, refuses another leaf with the same
name, refuses the right leaf presented with another private key).

**3.4 Authorisation: a viewer-role token.** On the production host the operator creates one token for staging:
`wardenlens token create --name <label> --role viewer` (ADR 0009 section 1: tokens keep working; there is no API to mint tokens). The
plaintext is shown once and goes into `/etc/wardenlens-staging/restream-token/token` (mode 0400 or 0600, owned by staging's uid, at most
256 bytes, one optional trailing newline, printable ASCII, begins `wl_`). It never appears in argv, the environment, a compose file, a
shell history or a log (SEC-6, ADR 0006 section 6); the exact command sequence is #329's, with the requirement stated. The file is **read
at every connection attempt** from a directory mount, so a rotated token needs neither a restart nor a recreate. Revocation
(`wardenlens token revoke <id>`) ends a running stream on the 30 s recheck of ADR 0008 section 6 **only while the principal cache is
healthy**: with a stalled refresher a revocation can take up to 300 s to reach a new request and **390 s** to end an open stream
(ADR 0009 section 7 and risk 7). Staging sees `wlnd` code 4 or a `401` and reports `restream_auth`.

- **What the token can do, stated.** A `viewer` token reads everything a viewer reads (cameras, recordings, events, live) and can take its share of the per-principal caps (clips, recordings downloads and event sockets, ADR 0008
  section 7, ADR 0007 section 9), not only live video. Staging runs newer, less-verified code than production, so a compromised staging
  can read production video and use those shares. Mitigations: one dedicated token for staging (revoke it alone), the internal network (no
  route to the LAN from that path), pinned TLS, staging's own uid, host name and certificate, and the caps below. The proper fix is a
  narrower scope (open risk 1; the follow-up "token scope narrower than a role", one of the follow-up tickets filed when this ADR merges); ADR 0009 has only the two roles,
  so this ADR does not invent a third.
- **Caps it consumes on production.** Each staging stream is one live stream of `live.max_streams` (default 32) and of the token's
  `live.max_streams_per_principal` (default 16), and one of the 256 connection permits. **Rule: staging cameras (main streams plus any
  sub leases) must not exceed `live.max_streams_per_principal`, and production's `live.max_streams` must leave room for the people who
  watch.** At 16 the limit is 16 concurrent staging streams; over it production answers `429` and staging reports `restream_busy`. More
  cameras need more tokens, which v1 does not support (open risk 2).

**3.5 Parsing the response.** The body is untrusted input (SEC-2, like a camera). A new pure streaming reader in `core::mp4box` (name
`LiveBoxReader`, no I/O) turns bytes into events; an `ingest` module `restream` wraps it as a `StreamSource`/`FrameSource`.

| rule | value |
|---|---|
| box header | 8 bytes, size and type; **size 0, size 1 (largesize) and sizes 2 to 7 are refused**; the maximum box size is 8 MiB + 4 KiB (`MAX_SAMPLE_LEN + 4 KiB`, ADR 0008 section 4) |
| order | `ftyp`, `moov` once, then `moof` + `mdat` pairs, then `wlnd`; anything else out of order (a second `moov`, an `mdat` without `moof`, a `moof` before `moov`) is a protocol failure |
| unknown boxes | skipped (never passed on) provided the size is within the bound; the same refusals apply to their sizes |
| `ftyp` + `moov` | together at most 64 KiB; must hold a single H.264 video track with `mdhd` timescale 90 000; the `avcC` must have a 4-byte length prefix (`lengthSizeMinusOne` 3) and exactly one SPS and one PPS, each at most 4096 bytes |
| `moof` | at most 4 KiB; exactly one `mfhd`, one `traf`, one `tfhd`, one `tfdt`, **one sample**, no base data offset (the checks `fragment_table` already makes); `mfhd` numbers must increase by exactly one, and each `tfdt` must equal the previous `tfdt` plus the previous duration (a hub spans a loss in the fragment before it, so a hole is never conforming; pinned on the producer side by `crates/wardenlens-live/tests/adversary_279.rs`): **a gap, repeat or jump is a `Protocol` failure** (fail closed, reconnect as a new session) |
| `mdat` | the sample's AVCC bytes: at most 8 MiB (core's `MAX_FRAME_BYTES`, `recording/segmenter.rs`); **the payload length must equal the `trun` sample size, and the 4-byte length prefixes must tile the payload exactly** (no zero length, no prefix running past the end, no remainder), otherwise `Protocol` (a test per case); the payload is the access unit with no parameter sets, as the recorder writes it |
| `wlnd` | size exactly 9 and code 1 to 5; **after it only EOF**: a trailing byte of any kind, a size other than 9 or a code outside 1 to 5 is a protocol failure |
| EOF without `wlnd` | `source_lost` (a connection abort, R9, or a crash) |
| buffering | the reader holds at most one box plus the chunk in hand; never the body |
| time | connect (TCP, TLS and response head together) at most `connect_timeout = restream.production_sub_start_secs + 7 s` (default 8 + 7 = **15 s**; at most 22 s, because the largest restreamable production value is 15 (derived below); `cli` sets `SupervisorConfig::connect_timeout`; the default 10 s is too short for a first `stream=sub` request, because production waits up to its `live.sub_start_secs` for its sub session before it sends the response head, ADR 0008 section 1, and the margin covers the TLS handshake and scheduling); no byte for the supervisor's `idle_timeout` (10 s, `FrameTimeout`) reconnects |

**Constants live in core, not in the adapters.** `core::mp4box::live` cannot import `wardenlens_mp4::TIMESCALE` or `MAX_SAMPLE_LEN`, or
`ingest`'s `MAX_PARAM_SET_BYTES`/`MAX_FRAME_BYTES` (the dependency direction forbids it). Core therefore defines
`LIVE_TIMESCALE` (90 000), `LIVE_MAX_BOX_BYTES` (8 MiB + 4 KiB) and `LIVE_MAX_PARAM_SET_BYTES` (4096), and **reuses its own
`MAX_FRAME_BYTES`** (8 MiB) for the access unit; a **drift test in the crate that sees both sides** (`ingest` for `MAX_PARAM_SET_BYTES` and its own
`MAX_FRAME_BYTES`, `mp4` for the timescale and `MAX_SAMPLE_LEN`) asserts each equals its counterpart, so a change on either side fails a test.

**Mapping to core `Frame`** (the staging recorder is unchanged):

| `Frame` field | from |
|---|---|
| `data` | the `mdat` payload, byte for byte |
| `is_keyframe` | `FragmentEntry::first_sample_sync` (the `trun` sample flags) |
| `rtp_ts_90k` | the low 32 bits of the fragment's `tfdt` (90 kHz; `MediaClock` unwraps it, ADR 0005 section 2) |
| `arrival` | the injected `Clock` at the moment the last byte of the fragment arrived |
| `params` | `Some` on the first frame of every connection (parsed from the `avcC`); never again (a parameter change ends the epoch, so it arrives as a new connection with a new `moov`) |
| `discontinuity` | `true` on the first frame of every connection and on no other (a chain break is a `Protocol` failure, 3.5, so the next connection's first frame carries the flag) |

- **Why every connection is a new session.** A reconnect to the same hub resumes at the current GOP's keyframe (ADR 0008 section 1), up to
  a GOP older than the last frame staging saw, and an epoch that restarted with the same parameters has an identical init segment and
  `tfdt` counting from 0, so a duplicate cannot be told from a fresh frame. The first frame is flagged, the staging recorder closes its
  segment and re-bases its clock (ADR 0005 section 2), and **staging recordings may repeat up to one GOP after each reconnect**. Accepted
  for a test instance.
- **Two timing effects, accepted.** (1) After a reconnect the first frames are the current GOP from its keyframe (up to a GOP of video
  older than live) but are stamped with the **arrival** time of the burst, so the first staging segment after a reconnect is dated up to
  one GOP late relative to the scene. (2) See the retention clock in Decision 7 (a boot before the clock was set).
- **Not a bit-exact copy of production's recording.** The live copy can lose frames production recorded (the tee drops under byte-budget
  pressure, ADR 0008 section 1), and a loss on production shows in staging as one long-duration frame (the hub spans the gap) rather than a
  flagged discontinuity. Staging proves the release works; it is not a second archive.

**3.6 Failures, reasons and retry.** One `RestreamError` variant per observed cause (ERR-6); the **reason code** groups causes the
operator treats alike (two variants may share a code); the code is the only cause text that the connection state, the notices, the camera JSON, the events socket and the log
carry (no URL, no token, no address, SEC-6); the camera id may appear. **Where the code goes (stated against the tree):** today a
camera's connection state carries only `error_kind` (five values, `core::connection::state`), which the supervisor derives from
`FailureKind` and which the camera JSON and the events socket repeat, so `PinMismatch`, `Auth`, `Class` and `Forbidden` would all show
as `auth`. A **reason code field** is therefore added by a Downstream task (see its row): a bounded string on the connection state,
carried to notices, the camera JSON (OpenAPI regenerated) and the events socket. **What exists today** is `error_kind` (coarse); **what
arrives with that task** is the reason code. Until it lands, the restream source **logs** the reason code (camera id and code only)
at each failed attempt, and the operator reads it there. `IngestError` gains one variant, `Restream(RestreamError)`, with
the `Copy` enum below (`#[non_exhaustive]`, one test per variant). `failure_kind` maps it as the last column. The supervisor's
`ConnectionPolicy::DEFAULT` applies: 2 s growing to 5 s, `Degraded` after 180 s of failures, background retries at the cap
afterwards, no fallback to a direct connection. **There is no per-error delay.** The supervisor has no hook for one. Its backoff (2 s growing to 5 s with jitter, `core::connection::Backoff`,
`backoff.rs`) **can retry before a `Retry-After: 5` has elapsed**, and that is accepted: production's `429` and the admission `503`s
(`use_ws`, `source_unavailable`) are header-only refusals, so an early retry is cheap there. **A `503` for a subscribe timeout is not
cheap:** it comes after hub work and after the request held a live slot for up to the subscribe wait (at most 25 s, below), so
retries on it can pile on production's hub; the supervisor's 5 s cap bounds the rate to one open per stream per 5 s. A longer `Retry-After` is not honoured in v1 unless #328 adds a per-error
delay hint to `IngestError`. `ConnectionPolicy::DEFAULT` applies for the backoff, the 180 s budget and the stability window; the **one
field `cli` overrides for restream sources is `connect_timeout`** (3.5, derived from production's `live.sub_start_secs`), and the channel
capacity (Decision 1, memory bullet).

| observation | `RestreamError` | reason code | `FailureKind` |
|---|---|---|---|
| TCP connect refused or reset, no route | `Unreachable` | `restream_unreachable` | `Refused` |
| connect, TLS or response head not done in time | `ConnectTimeout` | `restream_unreachable` | `Timeout` |
| no byte for the idle timeout | `IdleTimeout` | `restream_source_lost` | `Timeout` |
| TLS: pinned leaf mismatch, bad signature | `PinMismatch` | `restream_pin_mismatch` | `Auth` (no request byte was sent) |
| token or pin file unreadable, wrong owner or mode, over the cap, malformed | `Secret` | `restream_config` | `Other` |
| `401`, or `wlnd` 4 (`auth`) | `Auth` | `restream_auth` | `Auth` |
| `403 transport_not_allowed` | `Class` | `restream_class` | `Auth` |
| any other `403` (origin, CSRF header or a role refusal; a bearer caller should see none of them) | `Forbidden` | `restream_auth` | `Auth` |
| `400` (bad query: a bug in this client or a version mismatch) | `BadRequest` | `restream_protocol` | `Protocol` |
| `405` | `BadRequest` | `restream_protocol` | `Protocol` |
| `404` (unknown camera id, **or** `stream=sub` for a camera with no sub stream mapped) | `UnknownCamera` | `restream_camera_unknown` | `Protocol` |
| `422 codec_unsupported` or `b_frames_unsupported` | `Unsupported` | `restream_unsupported` | `Protocol` |
| **any `429` or `503`**, coded or not (caps, `use_ws`, `source_unavailable`, and the uncoded `503` with `Retry-After: 5` of a subscribe timeout, `crates/wardenlens-api/src/live/mod.rs:466`) | `Busy` | `restream_busy` | `Refused` |
| any other `5xx` | `UpstreamError` | `restream_unreachable` | `Refused` |
| `wlnd` 1 (`restarted`) | `Restarted` | `restream_restarted` | `Other` |
| `wlnd` 2 (`lagged`: the hub dropped this subscriber) | `Lagged` | `restream_restarted` | `Other` |
| `wlnd` 3, or EOF without `wlnd` | `SourceLost` | `restream_source_lost` | `Other` |
| `wlnd` 5 (`shutdown`) | `UpstreamShutdown` | `restream_unreachable` | `Refused` |
| a box, order or bound rule of 3.5 broken (including an `mfhd` or `tfdt` that does not continue the chain); a `3xx`; a wrong header | `Protocol` | `restream_protocol` | `Protocol` |

**Production down.** Staging's cameras go `Backoff` and, after 180 s, `Degraded` with `restream_unreachable`; recording has gaps for
that time; staging's own health stays green (Decision 1). When production returns staging reconnects within the 5 s cap; the first frame is
flagged. A production **promote or rollback** is a gap of unmeasured length (it includes the state snapshot copy or the restore, Decision 8); a gap over 180 s shows `Degraded` in staging for the excess, and nothing is lost beyond the recording gap. **There is no automatic fallback to direct**: it would silently double the client count and hide the outage. `restream.direct` is a manual
per-camera switch.

### 4. Configuration of the restream (core config, owner: a core task, filed before #329; Downstream)

```toml
[service]
environment = "staging"

[restream]                        # required in staging, refused in production
upstream   = "https://10.254.0.2:8080"                      # production, on the restream network
token_file = "/run/restream-token/token"     # inside a read-only directory mount (Decision 2)
pin_file   = "/run/restream-pin/production-leaf.pem"
direct     = []                   # camera ids that connect to their camera themselves
production_sub_start_secs = 8      # production's live.sub_start_secs (copied; 2 to 15 is restreamable, 16 to 30 is refused); connect timeout = this + 7 s

[live]
max_streams = 4                   # staging has few viewers (memory bound, Decision 1)
sub_start_secs = 20               # at least the 15 s restream connect timeout + 3 s = 18; at most 25 (the server's own ceiling, below)

[cameras]
allow_changes = false             # the default; `true` is refused in staging
lent = []                         # camera ids staging may change; each must also be in restream.direct
```

| key | default | rule (typed error each, names the key and the observed cause, no value echoed) |
|---|---|---|
| `restream.upstream` | unset | `https://<IP literal>:<port>`: IPv4, or IPv6 in brackets; an explicit port 1 to 65535; no path, query, fragment or userinfo; at most 64 bytes. The address must be loopback, RFC 1918, unique-local or link-local (the default `Local` list of ADR 0008 section 8): a public, unspecified or multicast address is refused **in every operating mode**. **The Tailscale ranges are refused too, both the IPv4 CGNAT block and the tailnet IPv6 prefix** (named by reference to ADR 0015, not repeated), and the tailnet prefixes are tested **first**, before the unique-local range that contains the IPv6 one (the ordering of ADR 0008 section 8): the restream is host-internal traffic and never has a reason to cross a tailnet |
| `restream.token_file`, `restream.pin_file` | unset | absolute canonical paths (the config path rules); `upstream`, `token_file` and `pin_file` are all set or all unset; the file rules of 3.3 and 3.4 apply when opened, not at config load |
| `restream.direct` | `[]` | at most 64 valid camera ids, no duplicates |
| `restream.production_sub_start_secs` | 8 | 2 to 30 is the range of production's `live.sub_start_secs` (ADR 0008 section 1), which the operator copies; **2 to 15 is accepted, 16 to 30 is refused at config load** with a fixed typed error naming the key (`ProductionSubStartTooLong`) and the observed value class, never silently clamped; the arithmetic is below (`value + 7 + 3 <= 25`) |
| `live.sub_start_secs` in staging | at least `connect_timeout + 3 s`, at most 25 | staging's own sub-hub wait (ADR 0008 section 1, range 2 to 30) covers a restream open **and staging's own handler never waits longer than 25 s** (below): with the default 8 + 7 the minimum is 18 and the example sets 20; a value under the minimum is refused when `[restream]` is set, and a value over 25 is refused too (it could never take effect) |
| staging with **no `[restream]` table** | refused | the typed error names the table; there is no silent direct fallback |
| a camera that is **neither restreamed nor in `restream.direct`** (a staging with `upstream` unset and a camera not listed) | refused at start-up | names the first camera id and `restream.direct` |
| `[restream]` with `service.environment = "production"` | refused | production never reads another instance (no loop, no inverted dependency) |
| `cameras.allow_changes = true` with `service.environment = "staging"` | refused | ADR 0012 section 11 defaults to `false` everywhere and production sets `true`; this ADR makes `true` **an error in staging**, so "never unless explicitly lent" cannot be undone by one key |
| `cameras.lent` id not in `restream.direct` | refused (staging) | a camera change needs a camera connection; a restreamed camera has none |

- **Where 25 s and 15 come from (derived from the code; the arithmetic is the rule).** There are **two** servers with the same ceiling.
  Each handler waits for its subscribe only `min(sub_start, REQUEST_TIMEOUT - SUBSCRIBE_MARGIN - time already spent)`, at most
  **30 s - 5 s = 25 s** (`REQUEST_TIMEOUT` at `crates/wardenlens-api/src/lib.rs:178`; `SUBSCRIBE_MARGIN` and `subscribe_wait` at
  `crates/wardenlens-api/src/live/mod.rs:265-271`), after which it answers `503`. (1) **Production** serves the restream's first
  `stream=sub` request after up to `value` s (its `live.sub_start_secs`, capped at 25). (2) **Staging** waits for the restream open
  through its own sub-hub, so staging's `live.sub_start_secs` is capped by the **same 25 s** and must cover the connect timeout plus a
  margin. With `connect_timeout = value + 7 s` (7 s for TCP, TLS and scheduling) and staging's margin of 3 s:
  `value + 7 + 3 <= 25`, so `value <= 15`. **15 is the largest restreamable production value.** A value of 16 to 30 is refused at
  config load (`ProductionSubStartTooLong`); the operator lowers production's `live.sub_start_secs` to at most 15 or lists the camera
  in `restream.direct`. The staging `live.sub_start_secs` is then between `value + 10` and 25 (18 to 25 for the default 8; the example
  20); the earlier "at most 28" could never take effect, because the server caps the wait at 25.
- **Which cameras use the restream.** In staging with a `[restream]` table, **every camera not in `restream.direct`** takes the restream
  for video, and **no driver of any kind is started for it**: no ONVIF PullPoint, Baichuan, Dahua or Tapo session, no discovery
  (ADR 0012 drivers, ADR 0007 native events). That is what makes "one client" true for events as well as video, and it is a second
  reason camera changes cannot happen: the seeded camera list carries no credential reference, so staging's vault holds no camera
  secret for a restreamed camera. Only a `direct` camera gets drivers, a credential entered by hand in staging's own vault, and the
  possibility of a change when it is also in `cameras.lent`. The Phase 2 native-event features are therefore exercised in staging
  only on `direct` cameras (open risk 4).
- **No silent direct fallback.** A staging instance **refuses to start** unless every camera is either restreamed or named in
  `restream.direct`. A `[restream]` table with `upstream`, `token_file` and `pin_file` unset is legal (a lone staging, for example before
  the cut-over) but then **every camera must be listed in `direct`**; the check runs at start-up against the camera store (a pure
  function in core, input: the camera ids), and the refusal names the first camera id and the key (`restream.direct`) in a typed error.
  A staging config with no `[restream]` table at all is a config error naming the table. A direct connection is therefore always an
  explicit per-camera opt-in (a `lent` camera is one, since `lent` must be in `direct`), never the result of a missing section.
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
| `core::mp4box::live` | `LiveBoxReader`, `LiveBox`, `LiveReadError` (one variant per refusal of 3.5), `avcc_param_sets` (SPS and PPS out of an `avcC`), the three `LIVE_*` constants of 3.5 (and the reuse of `MAX_FRAME_BYTES`) | nothing new (extends `table.rs` helpers) |
| `core::restream` | `RestreamConfig`, `RestreamError`, the reason codes, the pure checks of Decision 4 (including the address-class check) | core only |
| `core::connection` | the `Upstream` and `UpstreamBody` ports: `fn open(&mut self, &UpstreamRequest) -> impl Future<Output = Result<Self::Body, RestreamError>> + Send`; `fn next_chunk(&mut self) -> impl Future<Output = Result<Option<Bytes>, RestreamError>> + Send` | core only |
| `ingest::restream` | `RestreamSource<U: Upstream, C: Clock>` implementing `StreamSource`; the `LiveBoxReader` to `Frame` mapping of 3.5; **no HTTP and no TLS here** | core only (unchanged rule) |
| **new crate `wardenlens-restream`** | the HTTPS adapter: implements `Upstream` with the hyper client, `wardenlens-tls` pinned connector, `fsutil` for the two files | core, `tls` (**owner ruling 2026-12-06: ADR 0016 R2 extended**), `fsutil` (ADR 0005 section 11 extended); third-party: `hyper`, `hyper-util`, `http-body-util`, `tokio`, `bytes`, all already in `Cargo.lock` |
| `cli` | wiring: builds one `RestreamSource` per restreamed camera, the staging `SubSessionControl` over it, refuses to start drivers for restreamed cameras | all |

The new crate does not depend on `ingest` (adapters never depend on each other; the port lives in core). It depends on `tls` like the
vendor adapters, under the owner's extension of ADR 0016 ruling R2 on 2026-12-06 (the pinned connector and opaque types only); it names no `rustls` or `tokio_rustls` item, so the `deny.toml` wrappers and the source scan need no
change. **No new third-party crate** (so no `cargo deny` change).

### 6. Authorisation and isolation summary

| asset | production | staging |
|---|---|---|
| users, sessions, CSRF key | own `index.db` | own `index.db`, created empty (`wardenlens user add`); never copied |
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

### 7. Staging storage (amends ADR 0005 sections 6, 8 and 11)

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
  `max_actions_per_tick` after the floor actions, as the row cap does. **The retention clock** (a wall-clock rule must not be erased by a
  clock step, ADR 0005 section 2): step (2) uses `now_retention = min(wall_now, wall_at_start + monotonic_elapsed_since_start)`, both read
  by the adapter and passed to the pure planner as one input. A forward wall step then does not age segments (the monotonic term stays
  behind), and a backward step does not either (the wall term is the smaller); a step while the service is stopped is accepted at the
  next start. **Residual, stated:** if the host boots with a wrong clock and NTP then corrects it **forward**, `wall_at_start + monotonic`
  stays at the old, earlier time until the next restart, so retention deletes later than configured by the size of the correction (the safe
  direction; the byte cap still binds). A bounded forward advance per tick (the 10 s rule of ADR 0005 section 2) would close it and is not
  adopted, to keep the pure planner's input a single instant. A test per direction of step, and one for the restart, are required. The counted bytes are the closed segments the index holds. **The
  cap is retention, not a hard disk limit**: the hard limit is still the floor. The overshoot is bounded by the recording rate times (one
  30 s tick plus the 120 s hard segment maximum, ADR 0005 section 2), about 360 MB at the reference rate, under 1 % of 50 GB.
- **Staging values:** `hot_max_bytes = 50000000000`, `hot_retention_secs = 86400`, `hot_min_free_percent = 30`. At the reference
  recording rate 50 GB is about 5.9 h (50 / 205.09 days), so the cap binds before the 24 h age unless staging records fewer cameras or
  lower rates; both limits stay because the plan states both.
- **The floor is higher in staging than in production (30 against 25).** Both instances plan against the **same** SSD, so if the volume
  drops under a floor, staging, with the higher floor, deletes its own video first and production's video is kept. The operator's
  check at deploy time uses the **binding** floor, staging's 30 %: `capacity x 0.30 + production hot peak + hot_max_bytes + foreign data <=
  capacity`. At the ADR 0005 section 10 numbers: 279.7 GB (932.3 x 0.30) + 102.5 GB (12 h) + 50 GB = 432.2 GB against 932.3 GB.
- Each instance has its own hot root and takes its own `flock` on `<hot_root>/.wardenlens.lock` (ADR 0005 section 8), so two instances
  on different roots do not collide.

### 8. Image tags, promotion and rollback

- **One image, retagged, never rebuilt.** CI or the owner builds `wardenlens:main-<sha12>` (`docker build --target runtime`), it
  runs in staging, and promotion is `docker tag wardenlens:main-<sha12> wardenlens:vX.Y.Z`: production runs the **exact image staging
  tested**. The ADR does not choose a registry (CI auto-deploy and the registry are human work, Phase 3).
- **Tags are not identities; image IDs are.** The env files record the **image ID** (`sha256:...`, `docker image inspect --format
  '{{.Id}}'`) next to every tag: production's `.env` holds `WARDENLENS_TAG`, `WARDENLENS_IMAGE_ID`, `WARDENLENS_TAG_PREVIOUS`,
  `WARDENLENS_IMAGE_ID_PREVIOUS`, **`WARDENLENS_SNAPSHOT_PREVIOUS`** (the name of the snapshot directory that the promotion wrote, below), **`WARDENLENS_PROMOTE_PENDING`** (the tag of a promotion that has not yet become healthy; absent otherwise) and **`WARDENLENS_ROLLBACK_PENDING`** (`<from-tag>,<to-tag>,<snapshot name>`, set while a rollback has not yet made the older image healthy; absent otherwise; both markers are defined once, below); `deploy/staging/.env` holds `WARDENLENS_STAGING_TAG` and `WARDENLENS_STAGING_IMAGE_ID`. `scripts/promote` (1) requires that
  the ID of the staging tag equals the **running** staging container's image ID (what was tested is what is promoted); (2) **refuses to
  tag an existing `vX.Y.Z` that points at a different ID** (a release tag is never moved); (3) after tagging, checks that
  `wardenlens:vX.Y.Z` resolves to the recorded ID. `scripts/rollback` checks that `wardenlens:<previous tag>` still resolves to the
  recorded previous ID and refuses otherwise (a retag or a prune must not silently change what "previous" runs).
- **Promote** (`scripts/promote vX.Y.Z`, #329): (1) the tag matches the production pattern, the image exists, the ID checks above pass, **the image of the current `WARDENLENS_IMAGE_ID` still exists by ID** (its binary runs the snapshot of step 3; a pruned one stops the script here, before production is stopped), **the requested tag is not equal to the current `WARDENLENS_TAG`** (otherwise it exits non-zero with the fixed message `tag is already the running tag; use scripts/rollback`, changing nothing), **and no promotion is pending** (`WARDENLENS_PROMOTE_PENDING` is absent or empty in `.env`; otherwise it exits non-zero with the fixed message `a promotion is pending and never became healthy; run scripts/rollback, or clear WARDENLENS_PROMOTE_PENDING in .env by hand after a repair`, changing no file and writing no snapshot), **while no rollback is pending, checked before the consistency check** (`WARDENLENS_ROLLBACK_PENDING` absent, so that a `.env` in the middle of a rollback, whose two markers disagree with `WARDENLENS_TAG` by design, gets this message and not `inconsistent .env`; otherwise it exits non-zero with the fixed message `a rollback is pending and the older image never became healthy; re-run scripts/rollback to resume it, or clear the markers by hand as docs/deploy.md says`, changing nothing: a promote then would snapshot the state the newer image migrated and lose the real pre-promote snapshot), **and the `.env` is consistent** (the table in the next bullet; anything else exits non-zero with `inconsistent .env`, changing nothing). **Why a marker and not a health check:** after a failed step 5 the new image is the current one but never became healthy; a re-run with *any* tag, a new one included, would move that never-healthy tag into `_PREVIOUS`, lose the rollback target, and snapshot the already migrated state as `WARDENLENS_SNAPSHOT_PREVIOUS`. The marker is written by step 4 and cleared only by a **healthy** step 5, so it records exactly "this promotion never became healthy". A release that was healthy and broke days later carries no marker, so it **can be fixed forward with a new tag** (rolling back would lose days of data); a never-healthy one has `scripts/rollback` (which clears the marker only after the older image is healthy) or a repair followed by the manual clear defined in the next bullet. A health check would instead refuse the first promote (below) and every fix-forward. **The first promote:** only when `WARDENLENS_TAG`, `WARDENLENS_IMAGE_ID`, the `_PREVIOUS` pair, `WARDENLENS_SNAPSHOT_PREVIOUS` and **both** pending markers are **all absent** (the first deploy: Owner action 1 takes the old project down and records nothing; any other mixture is an inconsistent `.env` and is refused, never treated as a first deploy), promote runs **without a previous image and without a snapshot**: step 2 stops nothing (no project runs; it checks that), step 3 is skipped, step 4 writes `WARDENLENS_TAG`, `WARDENLENS_IMAGE_ID` and the marker and **records no `_PREVIOUS` and no `WARDENLENS_SNAPSHOT_PREVIOUS`**, and `scripts/rollback` refuses with a clear message until a second promote has succeeded (that one records the first release as `_PREVIOUS`, with a snapshot). It runs **no prune** (there is no snapshot to keep or remove). **A failed first promote** (step 5) leaves `WARDENLENS_TAG`, `WARDENLENS_IMAGE_ID` and the marker with no `_PREVIOUS`: promote then refuses (pending) and rollback refuses (no previous image), so the way out is the manual clear of the first promote in the next bullet. The checks are made before step 2, so nothing has been stopped when it refuses; after them, and still before step 2, the script **sweeps** ("Hygiene" below);
  (2) stop production (`stop_grace_period` 15 s); (3) **snapshot the state** (below), with the `wardenlens` binary of the **current** image (the older one, still the running image until step 4), extracted by image ID as rollback does (the service uid paragraph below); (4) write `.env` atomically with the previous tag
  and ID moved to the `_PREVIOUS` variables, **`WARDENLENS_SNAPSHOT_PREVIOUS` set to the final (renamed) name of the snapshot step 3 wrote, and `WARDENLENS_PROMOTE_PENDING=<tag>` set**; (5) `docker compose -p wardenlens-prod up -d --no-build --wait --wait-timeout 120`; when it is healthy, rewrite `.env` atomically **without** `WARDENLENS_PROMOTE_PENDING` (if that write fails the marker stays and the script exits non-zero) and run `wardenlens state prune`. Exit
  non-zero if not healthy in 120 s (the marker stays); **no automatic rollback** (a human decides). **The recording gap is the whole of steps 2 to 5,
  including the snapshot copy, whose time grows with the size of the index** (up to the 1 000 000 segment rows of ADR 0005 section 6); it
  is not "tens of seconds" and is **not measured here** (#330 measures it on the host). Staging shows `Backoff` for a gap under 180 s and
  `Degraded` for the excess (3.6), for a **promote and a rollback alike**.
- **The two pending markers, the `.env` states and the manual clear (defined here, once).** `WARDENLENS_PROMOTE_PENDING=<tag>` is written by promote step 4 and cleared by a healthy step 5, or by the final write of a rollback. `WARDENLENS_ROLLBACK_PENDING=<from-tag>,<to-tag>,<snapshot name>` is written by rollback step 3, in the **same atomic `.env` write as the swap**, before anything is started, and is cleared only by the **final write** of a rollback, which is made after the older image is healthy and the state check (rollback, below) has passed, and which also clears `WARDENLENS_PROMOTE_PENDING` **and removes the `_PREVIOUS` pair and `WARDENLENS_SNAPSHOT_PREVIOUS`, leaving state (b) with `WARDENLENS_TAG` equal to `<to>`** (never at the swap; the `_PREVIOUS` pair then names the newer image the rollback left, and keeping it would let a second `scripts/rollback` swap forward to the release that was just rolled back from): `<from>` is the newer tag being rolled back from, `<to>` the older tag, and the snapshot name equals `WARDENLENS_SNAPSHOT_PREVIOUS`. **Consistent `.env` states, the only ones `scripts/promote` and `scripts/rollback` accept** (anything else exits non-zero with `inconsistent .env` naming the variables that disagree, changing nothing): (a) none of `WARDENLENS_TAG`, `_IMAGE_ID`, the `_PREVIOUS` pair, `WARDENLENS_SNAPSHOT_PREVIOUS` and the two markers (the first promote); (b) `WARDENLENS_TAG` and `_IMAGE_ID` only (a first release, **or a release a rollback has completed**: the final write of a rollback removes the `_PREVIOUS` pair and `WARDENLENS_SNAPSHOT_PREVIOUS`, below); (c) all of `WARDENLENS_TAG`, `_IMAGE_ID`, the `_PREVIOUS` pair and `WARDENLENS_SNAPSHOT_PREVIOUS`. In (b) and (c) `WARDENLENS_PROMOTE_PENDING` may be set and then, **when `WARDENLENS_ROLLBACK_PENDING` is absent, equals `WARDENLENS_TAG`; while `WARDENLENS_ROLLBACK_PENDING` is set (state (c) only), it equals `<from>`, which is `WARDENLENS_TAG_PREVIOUS`**: a rollback's swap leaves `WARDENLENS_PROMOTE_PENDING` as it was, and it named the never-healthy newer tag, which the swap moved into `_PREVIOUS`, so comparing it with `WARDENLENS_TAG` after the swap would refuse every resume. **Order of the checks, in both scripts: the rollback marker first** (promote refuses on it, rollback resumes on it), **then** this consistency check, which picks the comparison by whether the rollback marker is set. In (c) only, `WARDENLENS_ROLLBACK_PENDING` may be set and then its `<to>` equals `WARDENLENS_TAG`, its `<from>` equals `WARDENLENS_TAG_PREVIOUS` and its snapshot equals `WARDENLENS_SNAPSHOT_PREVIOUS` (a rollback swaps the tag sets, so after its step 3 `<to>` is the running tag). A marker with no `WARDENLENS_TAG`, `WARDENLENS_ROLLBACK_PENDING` in (a) or (b), or a half-present pair is inconsistent. **The manual clear, the only one, in `docs/deploy.md` and quoted by the scripts' refusal messages:** (i) a never-healthy release the operator has repaired and does not want to roll back: delete the `WARDENLENS_PROMOTE_PENDING` line; (ii) a rollback the operator abandons, **and the way out of every refusal that names this clause** (an incomplete quarantine, a missing `index.db` or `vault.db`, a restore that already completed, a cause that is not the schema): stop the project, inspect the quarantine `<parent>/quarantine-*` the refusal names (the one with no `restore-complete` file is a restore that did not finish; its files are the state), move the files back by hand or remove the directory after deciding, then delete **both** marker lines, and only after deciding by hand which image and which state files production is to run (a half-done rollback may leave the older image on the newer schema); (iii) **a failed first promote**: `docker compose -p wardenlens-prod down`, then delete the `WARDENLENS_TAG`, `WARDENLENS_IMAGE_ID` and `WARDENLENS_PROMOTE_PENDING` lines, which returns the `.env` to state (a) so the next promote is a first promote again.
- **The service uid is read, not assumed.** Every copy and move below runs as production's service uid, taken from production's `.env`
  (`WARDENLENS_UID` and `WARDENLENS_GID`, default 10001) **and checked against the owner of the state directory** (`fstat` of the opened
  directory); the script refuses if they differ. It runs `setpriv --reuid=<uid> --regid=<gid> --clear-groups` **on the host** (as `docs/deploy.md`
  does), never as root and never in a container: the `state` subcommands (`snapshot`, `diff`, `restore`, `prune`) have **no container run mode**. A one-off container has its own mount namespace (the state directory is `/var/lib/wardenlens` there, `compose.yaml:38-41`, and `/srv/wardenlens/state` on the host), and its own pid namespace, in which the holder check below would see none of the host's processes (`--pid=host` is not granted); a container's default AppArmor profile and dropped capabilities can also deny reading other processes' descriptors, so a check run there would see nothing or always refuse. **Accepted limit, stated:** root and programs that are not wardenlens (a `sqlite3` run by root, a backup tool) are trusted; the holder check does not defend against them. **Which binary, and where it lives.** `scripts/promote` (for `state snapshot` and `state prune`) and `scripts/rollback` (for `state diff` and `state restore`) take the `wardenlens` binary out of an image **by image ID** (`docker create`, `docker cp`, `docker rm`; refusing if the ID is not the one meant): promote takes it from the **current, older, still-running** image (`WARDENLENS_IMAGE_ID`, read before step 2; the new image is not started until step 5, and snapshotting needs no newer code), rollback from the **newer** image (above). The binary is written by root into a **root-owned** `mktemp -d /var/lib/wardenlens-scripts/bin.XXXXXXXX` directory (the template is fixed so that the sweep below can recognise it) (not under the snapshot parent, which the service uid owns and could use to swap a file root then executes), mode 0755, the binary 0755 root-owned, removed at the end of the script (a script that was killed leaves it; the next script sweeps it, "Hygiene" below), and run under `setpriv`. No root-written file is placed in a directory the service uid owns.
- **Snapshot (write) rules.** The snapshot parent `/srv/wardenlens/state-snapshots` is created once by the owner (Owner action 3: mode
  0700, owned by the service uid, **on the same filesystem as the state directory**, which the script checks by `st_dev`). A snapshot is
  written to `<parent>/<tag>/` (created by the uid, mode 0700) while the service is stopped. Every source is opened with `O_NOFOLLOW`
  and `fstat`ed as a **regular file** with a link count of one (a symlink, a directory, a device or a hard link is refused). **Both `index.db` and `vault.db` must exist in the state directory** (a missing one is refused before anything is written: a snapshot lacking either is not one a restore can use). Each file
  (`index.db`, `index.db-wal`, `index.db-shm`, `index.db-journal`, `vault.db`, `vault.db-journal`, whichever exist; **every sidecar the
  index opener knows**, `-wal`, `-shm` and `-journal`, `PendingJournal` and `StraySidecar` in `wardenlens-index` `open.rs`) is written as a **new file** (`O_EXCL`,
  mode 0600) under a temporary name, `fsync`ed and `rename`d to its final name **without replacing an existing name**. **Naming:** the
  snapshot is written to `<parent>/.incomplete-<tag>-<UTC yyyymmddThhmmssZ>/` and, after every file is `fsync`ed and the directory is
  `fsync`ed, the **directory** is renamed (no replace) to `<parent>/<tag>-<UTC yyyymmddThhmmssZ>/`. A snapshot directory is written once
  and never reused, and the timestamp makes the name unique per attempt, so a `<tag>` that was promoted, rolled back and promoted again
  does not collide with its earlier snapshot; an existing name is still refused. Only a complete (renamed) directory is ever restored from. The real path of the snapshot directory is
  checked by component to be strictly inside `/srv/wardenlens/state-snapshots/`, the same component and real-path rule as
  `scripts/staging-reset`. **Who prunes:** the `wardenlens state prune` subcommand, run as the uid on the host at the end of a successful promote, with the binary of the pre-promote image ("Which binary" above; never by shell `rm`, never as root). **It takes no state lock and runs no holder check, because it opens no state file, but it takes the script lock:** every `state` subcommand that writes under the snapshot parent (`snapshot`, `diff`, `restore`, `prune`) takes `.script.lock`, a non-blocking `flock`, itself (or is handed it, below) and refuses if it is held, so a manual `state prune` never meets a promote's snapshot, a rollback's `.diff-*` copy or a restore, and two scripts never run at once. **Where `.script.lock` lives:** in a **root-owned** directory, `/var/lib/wardenlens-scripts` (mode 0755, created with the lock file by Owner action 3; **the lock file is mode 0640, owned by root with the service gid as its group** (`root:<WARDENLENS_GID>`), so a subcommand run as the service uid can open it read-only and no other local user can open it, and so none can hold the `flock` and stall every promote and rollback; the directory also holds the scripts' `bin.*` directories), not in the snapshot parent that the service uid owns; the scripts and the subcommands open it with `O_NOFOLLOW` and **without `O_CREAT`** (a missing lock file is an error, never created), and a subcommand that is run as the service uid opens it read-only (`flock` needs no write access; the group read bit is what lets it). A script holds the lock for its whole run and passes the open descriptor to the subcommands it starts (`--script-lock-fd <N>`); a subcommand given the flag `fstat`s the descriptor and requires its `(st_dev, st_ino)` to equal the lock file's, then takes the `flock` on it (a no-op on the description the script already holds). It keeps the **last two complete** snapshots **by the snapshot timestamp** (the `<UTC yyyymmddThhmmssZ>` after the last `-` of the name, parsed and compared as a time; **never by name**, because `v1.10.0-…` sorts before `v1.9.0-…` and a later tag can sort before an earlier one; equal timestamps are broken by the full name; a name whose timestamp does not parse is not a complete snapshot, is never removed and is reported) and **never removes the directory named by `WARDENLENS_SNAPSHOT_PREVIOUS`** (read from `.env`, validated as a single path component), and removes other older complete ones
  and every `.incomplete-*` and `.diff-*` directory, opening the parent and each entry with no-follow, requiring the real path of each victim to be
  **strictly inside** `/srv/wardenlens/state-snapshots/` by component, refusing a symlink or a non-directory and never leaving the
  parent. **Quarantine directories (`quarantine-*`, below) are never pruned** (an operator removes them by hand). Snapshots and
  quarantine directories hold the vault, so both are **excluded from backups** like the key (ADR 0006 section 6).
- **Hygiene: free space, cleanup on failure, and the sweep (round 4).** The snapshot parent is on the **same filesystem as the state directory** (checked by `st_dev`), so an abandoned copy competes with the state for space. (1) **`state snapshot` checks free space first:** it `statvfs`es the snapshot parent and refuses, writing nothing, with the named error `not enough free space for the snapshot` unless the free bytes (`f_bavail * f_frsize`) are at least the sum of the sizes of the files it will copy plus a margin of 10 percent of that sum and 64 MiB. (2) **It deletes its own `.incomplete-*` directory on any failure** (a copy error, the second holder scan, a signal that it can handle, a refused source after the directory was made); a failure of the deletion itself is reported with the path. (3) **`state diff` deletes its `.diff-*` private copy on every exit**, normal, error or handled signal. (4) **The sweep:** a hard kill leaves what (2) and (3) could not remove, so `scripts/promote` (after its checks, before step 2), `scripts/rollback` (after its step 1 checks, before step 2) and every writing `state` subcommand (`snapshot`, `diff`, `restore`, `prune`; `prune --sweep-only` is the subcommand the scripts call, and removes **only** these, never a snapshot) remove every `.incomplete-*` and `.diff-*` directory in the snapshot parent and, **in the scripts only** (root owns them), every directory `bin.*` in `/var/lib/wardenlens-scripts` except the one the running script made itself. This is safe because it runs **with `.script.lock` held**: no other script or `state` subcommand is running, so none of those directories is in use. The same no-follow, strictly-inside and real-path rules as `state prune` apply (a symlink or a non-directory is never followed or removed; the script's sweep of `bin.*` requires a real directory owned by root). **#329 test:** below (row 11).
- **If promote fails before the new image starts (steps 2 to 4).** The `.env` is not written until the snapshot is complete (step 4
  follows step 3), so a failed snapshot (disk full, a refused source, a signal) leaves the `.env` as it was and an `.incomplete-*`
  directory (the `.env`, including `WARDENLENS_SNAPSHOT_PREVIOUS`, is untouched, and the old image has been started again, so neither the equal-tag refusal nor the pending refusal applies to the retry: the marker is written by the same atomic `.env` write as step 4, which did not happen). The script then **starts the old image again** with the old `.env` (this is recovery of the state that was running, not a
  rollback) and exits non-zero naming the failed step; if that start fails too it says plainly that **production is stopped**. A failure at
  step 4 (the atomic `.env` write) is the same. A failed **first** promote has no old image to start again; the script says so and that production is not running. The operator fixes the cause and re-runs `scripts/promote`; the timestamped snapshot name
  means the retry never meets a stale directory. A failure at step 5 is the existing "no automatic rollback" case.
- **Restore (the other endpoint) is a move-aside and then a place, never an overwrite.** The service must be stopped (the script checks
  that no container of the project runs; **`state diff` has the same precondition**, because a container that `restart: unless-stopped` keeps restarting would write between two reads). **Locks, taken and held for the whole operation** (the move-aside, the place and the verify;
  `state snapshot` and `state diff` take and hold the same three, and `state snapshot` also **the `index.db` `flock`**, for the whole operation): (a) the **state-directory process lock `wardenlens.lock`**
  that a running `serve` holds for its whole life (`crates/wardenlens-cli/src/commands/serve.rs:180`, an exclusive `flock` held until
  exit, `serve.rs:6-8`), which is what excludes a live service; (b) the **hot-root lock `<hot_root>/.wardenlens.lock`**
  (`crates/wardenlens-storage/src/probe.rs:20`, ADR 0005 section 8), taken on the **host** path: `<hot_root>` is the `real path` of `WARDENLENS_HOT_HOST` read from production's `.env` (the default of `compose.yaml:30` when the variable is not set), never the container's `/var/lib/...` hot path, which names a different path in a different mount namespace; (c) the **vault key-directory lock**
  (`DirLock`, `crates/wardenlens-cli/src/vault_cmd/session.rs:19-79`), so no `vault` write command or rekey runs. **The two lock-file names are final** (`wardenlens.lock` in the state directory, `LOCK_FILE_NAME` at `serve.rs:180`; `.wardenlens.lock` in the hot root, `HOT_LOCK_FILE` at `probe.rs:20`), and #329 and any later script use these names and no others. If any is held the
  script **refuses** and names the lock; nothing is moved. **Which path the vault lock is taken on.** `DirLock` is an `flock` on the **directory that holds the key file** (`key_dir`, `crates/wardenlens-cli/src/vault_cmd/session.rs:87-92`, the parent of `WARDENLENS_VAULT_KEY_FILE`). In the host's view that is `/etc/wardenlens/key`; in the container it is `/run/secrets`, where compose mounts the secret file (`compose.yaml:22-24,72-75`), which is a different directory object, so **a lock taken in a one-off container excludes nothing taken on the host and the reverse**. Rule: `state restore`, `state snapshot`, `state diff` and every `vault` write command (`vault rekey` and the rest) take the lock on **one** directory: the real path of the host key directory. The `state` subcommands run as the host binary (above). **Vault writes are host-only**, as `docs/deploy.md:101-111` already has it for `rekey` (on the host, as the service uid, with the deploy paths); the container entrypoint also refuses a key path other than the configured one (`docker/entrypoint.sh:24-26`), and the ADR grants no container mode that takes the lock. There is no bind-mount variant. **#329 test:** a lock held on the host key directory by one process makes a restore, a diff and a snapshot started the way the scripts start them refuse; a command whose key path is `/run/secrets/...` is refused by the script. **The `index.db` `flock` is named only for what it is:** `Index::open`
  takes it and releases it after the open (`crates/wardenlens-cli/src/wiring/index.rs:5`), so it covers **concurrent openers during an
  open** and nothing else; it is not a restore lock, and a running `serve` does not hold it. **Limit, stated, and the check for it:**
  `wardenlens token` (`commands/token.rs:152`), `import` (`commands/import.rs:897-898`), `camera add` (`commands/camera/add.rs:259-260`), `camera remove` (`commands/camera.rs:358`), `camera set` (`commands/camera.rs:333`) and the `user` writers `add`, `passwd`, `disable`, `delete` and `set-role` (`commands/user.rs:184`) take **no** process lock (`serve.rs:11-12`), and `camera add`, `camera remove` and `import` open `vault.db` themselves with no `DirLock` (`commands/camera/add.rs:259`, `commands/camera.rs:364-366` (the `Vault::open` of `camera remove`, which removes the camera's entries), `commands/import.rs:897`; `Vault::open` opens the file with `open_private_file`, `crates/wardenlens-vault/src/store.rs:195`), so a CLI process may have the index or the vault open while none of the three locks is held, and a token, a user or a camera change made after the move-aside began would be lost into the quarantine. Restore therefore also
  **requires that no process has the state files open**, and the `state` subcommand checks it **itself, with no `sudo` and no `fuser`**. (`Index::open` refuses an index file owned by another uid, `crates/wardenlens-index/src/open.rs:10-12`, and the files are mode 0600, so apart from root only processes of the service uid can hold them; the subcommand runs as that uid and can read their descriptors; root is the accepted limit above.) **The holder check, exactly:**
  1. *Files.* The five paths, built from the **real path of the state directory** (resolved once, by component, with the rules above) and the fixed names: `index.db`, `index.db-wal`, `index.db-shm`, `vault.db`, `vault.db-journal`. The index's `-journal` is not in the set (the opener refuses it, `PendingJournal`). A file that does not exist is skipped (an absent `-wal` has no holder). **Identity:** the subcommand opens each existing file **no-follow** (`O_NOFOLLOW`, read-only, the regular-file and link-count-one checks above) and `fstat`s the descriptor; the pair **`(st_dev, st_ino)`** of each is what is searched for. **Paths are never compared:** one file has different paths in different mount namespaces (`/srv/wardenlens/state/index.db` on the host, `/var/lib/wardenlens/index.db` in the container, `compose.yaml:38-41`), through a bind mount, and after a rename, and an unlinked file has none. These descriptors stay open until the command ends.
  2. *Processes.* Every numeric entry of `/proc`, except the subcommand's own pid. The uid filter reads the **`Uid:` line of `/proc/<pid>/status`** (**all four fields**: real, effective, saved and filesystem uid): a process is skipped as "another uid" only if **none of the four** equals the subcommand's own uid. The owner of `/proc/<pid>` is not used (it is root for a non-dumpable process of the same uid, which would be skipped by mistake). A pid that has gone (`ENOENT` or `ESRCH` on the status read) is skipped; any other error reading the status of a pid makes the check "could not run" (item 4).
  3. *Descriptors.* `/proc/<pid>/fd` is listed and each entry is `stat`ed (`stat`, not `lstat`: it follows the magic link, which resolves in the holder's own mount namespace to the real file); its `(st_dev, st_ino)` is compared with the five. `readlink` is used only to print the holder's view of the path in the message, never to decide. There is **no ` (deleted)` handling**: a file moved to the quarantine or unlinked is the same inode and still matches. A descriptor that closed between the listing and the `stat` (`ENOENT`) is skipped. Memory maps and the working directory are not looked at: the openers of these files keep a descriptor.
  4. *Result.* Any match is a holder: the command **refuses and names the pid** (never kills, never signals). **If the fd directory of a same-uid process (item 2: any of the four uids equal) cannot be read (any error other than the process having exited), or `/proc` cannot be listed, the check "could not run" and the command refuses, naming the pid and the error.** Only a process of **another uid** may be skipped, and the reason (another uid) is part of the message in verbose output. "Could not run" is never "no holder". **Accepted limit:** a root process or a program of another uid that opens the files is neither found nor defended against; root and non-wardenlens programs are trusted.
  5. *When.* **After** the three locks are taken (and, for a snapshot, the `index.db` `flock`), then **again right before the place step** (step 3 below), **by the same inodes** (the descriptors of item 1 are still open; a holder keeps its descriptor across the rename into the quarantine, so it still matches). A holder at the second check refuses and **keeps the quarantine** as it is, with its path printed; nothing is placed.
  6. *Where it runs.* On the host only (above). The host's `/proc` lists the processes of every container, and `stat` of `/proc/<pid>/fd/N` resolves across mount namespaces, so a container holder (a `docker compose run ... token create` during a restore) is found. The scripts have no container run mode for the `state` subcommands.
  **Residual, stated:** a process can open the files between the second check and the place step's first rename, or after the check of a snapshot's last scan; the window is microseconds to the length of a copy, not zero. The cure is #569 (the `token`, `import`, `camera` and `user` writers take `wardenlens.lock`, so the three locks exclude every opener); the `/proc` check then stays as a second line of defence (#569).
  **Snapshot is the same.** `state snapshot` takes the three locks, runs the holder check, and **holds the `index.db` `flock` (`lock_file`, `crates/wardenlens-index/src/open.rs:945-958`, `try_lock_exclusive` at `:948`, called by `open` at `:999`, and held until the unlock at `:1038`) for the whole copy**, on a descriptor it opened with no-follow and verified as a regular file; an `Index::open` that meets the held `flock` (every writer listed above that opens the index) waits for its own lock wait and then fails with `Busy` (`lock_file`, `open.rs:945-958`), so it never writes into a copy in progress. **A snapshot that meets an opener refuses, it does not wait:** the snapshot takes the `flock` with one non-blocking try (`try_lock_exclusive`), and a concurrent `Index::open`, which holds the `flock` for the length of its open (`open.rs:999` to `:1038`), makes the snapshot exit non-zero with a `Busy` refusal naming the lock, writing nothing; the operator re-runs it. The `flock` does not keep out a `vault.db` writer that takes no `DirLock` (`camera add`, `camera remove`, `import`; the rollback journal of `vault.db`, `crates/wardenlens-vault/src/store.rs:247`, is `DELETE` mode, so a copy can catch a hot journal), so the holder check runs **again after the copy and before the rename**: a holder at that point deletes the `.incomplete-*` directory and the command refuses, so a torn snapshot is never published under a complete name.
  **Restore, as the same uid,** with the **same no-follow, regular-file, link-count and real-path rules applied to both endpoints** (the
  state directory and the snapshot directory, whose real paths are checked by component):
  0. **before anything:** the snapshot directory must hold both `index.db` and `vault.db` (otherwise restore refuses, moving nothing: it would leave the state directory without one of them);
  1. create the **quarantine directory** `<parent>/quarantine-<UTC yyyymmddThhmmssZ>-<tag>/` (mode 0700, by the uid, `mkdir` that must not
     already exist; a symlink anywhere on its path is refused);
  2. **move every current state file that exists** (`index.db`, `index.db-wal`, `index.db-shm`, `index.db-journal`, `vault.db`, `vault.db-journal`) into
     it with `rename` that does not replace (`RENAME_NOREPLACE`); only the files that exist are moved;
  3. only after all moves succeeded, **place the snapshot files**: each is copied to a new temporary file in the state directory
     (`O_EXCL`, 0600), `fsync`ed, and `rename`d to its final name, which is now free; the directory is `fsync`ed;
  4. verify: **a sidecar that is absent from the snapshot is absent from the state directory**, so a newer `-wal`, `-shm`, `-journal` or hot
     `vault.db-journal` can never sit next to a restored database (SQLite would replay a WAL that does not belong to it and corrupt the
     index, or roll a vault journal into the wrong file);
  5. any failure in 2 to 4 stops at once, **leaves the quarantine as it is** (with **no `restore-complete` file**) and prints its path; nothing is deleted, and the operator
     can move the files back. The quarantine is kept for the operator to inspect and remove by hand;
  6. **last, only when 1 to 4 all succeeded and the directory is `fsync`ed:** write `restore-complete` (an empty file, `O_EXCL`, 0600, `fsync`ed, the quarantine directory `fsync`ed) into the quarantine directory. It is the only record that a restore finished: a quarantine without it is a restore that failed after its move-aside, or one whose place was disturbed (an opener that created `index.db` between the move-aside and the place). `rollback` reads it (below).
  **#329 tests it:** a planted stale `index.db-wal` and `-shm` (absent from the snapshot) are gone after a restore and sit in the
  quarantine; a hot `vault.db-journal` and a stale `index.db-journal` likewise (the opener would refuse it as `PendingJournal`/`StraySidecar`); **a lock holder
  makes restore refuse and a snapshot refuse, one test per lock** (a held state-dir `wardenlens.lock`, a held `<hot_root>/.wardenlens.lock`, a held vault key-directory lock: nothing moved, the lock named); **a process holding `index.db` open** (a fake holder, no lock) makes restore refuse naming the pid, and the same for each of the other four files (`index.db-wal`, `index.db-shm`, `vault.db`, `vault.db-journal`) and for a holder of a file that was already moved into the quarantine (the second check, which refuses and keeps the quarantine); **holder-check table:** an absent `-wal` and `-shm` are no holder; a same-uid process whose `/proc/<pid>/fd` is unreadable (a fake, a directory with mode 0) is "could not run" and refuses, **including one whose `/proc/<pid>` directory is owned by root** (the uid comes from `status`, not from the directory owner); the same process under another uid (all four `Uid:` fields different) is skipped, while a process with only one of the four fields equal (one row each for real, effective, saved and filesystem) is examined; an unlistable `/proc` refuses; a pid that exits between the listing and the read is skipped; **a descriptor that reaches a state file by another path is a holder** (a fake `/proc/<pid>/fd/3` that is a symlink to the file through a directory symlink; and, as an optional test that needs privilege, a holder under `unshare -m` with the state directory bind-mounted at another path, or a one-off container); **a different inode with a similar path is not** (`index.db.bak`, `index.db-wal2`, a copy of `index.db` elsewhere with its own inode, and the same inode number on another device); a descriptor on the opened inode after the file was unlinked is a holder (no ` (deleted)` string handling exists); the subcommand's own pid is not a holder; each case is mutation-checked (**compares by path**, killed by the other-path and similar-path rows; compares only `st_ino`, killed by the other-device row; treat unreadable as none; take the uid from the `/proc/<pid>` owner; compare only real and effective, killed by the saved-only and filesystem-only rows; scan only once; scan before the locks); **no `sudo` or `fuser` is run or needed** (the test environment has neither on `PATH`); **the scripts never run a `state` subcommand in a container** (a text test over `scripts/promote` and `scripts/rollback`; mutation: add a `docker compose run` of one); **a snapshot holds the `index.db` `flock`**: while a snapshot copy is in progress `Index::open` (a `token create`, an `import`, a `camera add`) **fails with `Busy`, or completes only after the copy ends** (never while it runs), and a second process cannot take the `flock` meanwhile; **a vault writer that appears during the copy** (a fake holder of `vault.db` started after the first scan) makes the snapshot refuse, delete its `.incomplete-*` directory and publish nothing (the second scan; mutation: skip the second scan); a snapshot that raced a `token create` is never published under a complete name; the three locks are still held **after** the place step finishes and until the command exits (a probe from a second process at the end); a planted symlink in the quarantine path, in the state directory and in the snapshot
  directory is refused with nothing moved; a state directory on another filesystem than the snapshot parent is refused; an existing
  quarantine name is refused. The `fsutil` calls (`open_regular_nofollow`, `create_new`, `rename_noreplace`) are the intended
  implementation, as a `wardenlens state snapshot` and `state restore` subcommand pair run as the uid, rather than shell `cp`.
- **Rollback** (`scripts/rollback`, one command; it can be re-run). **Which image runs `state diff`, `state restore`, `state recover` and `state verify-state`:** always **the image that wrote the current files, the newer one**, the "from" image. Before the swap that is `WARDENLENS_TAG`/`WARDENLENS_IMAGE_ID`; after the swap, and on every re-run, it is the **from** tag recorded in `WARDENLENS_ROLLBACK_PENDING` (which `.env` then holds as `WARDENLENS_TAG_PREVIOUS`/`_IMAGE_ID_PREVIOUS`); it is never inferred from "the previous variables", which name the newer image only after the swap. The older image would refuse a newer `user_version` (`SchemaTooNew`) and cannot read the index, and a restore's re-diff reads the current (migrated) index, so only the newer image can run them. They run **on the host**, as the service uid, with the binary taken from that image by image ID into the root-owned directory of "Which binary" above. **One more binary: the older image's.** Only the older binary can say whether the older image can read the index, so `state open-check` (below) is the one subcommand run with the binary of `WARDENLENS_IMAGE_ID` **after** the swap (that is `<to>`), extracted by image ID into the same root-owned directory; it never runs `diff`, `restore` or `recover`. **The flow, first run (no `WARDENLENS_ROLLBACK_PENDING`):** (1) refuse, before anything is stopped, unless the `.env` is in state (c) of the marker bullet (otherwise the fixed message `no previous image is recorded; there is nothing to roll back to` for state (b), which is a first release **or a release a rollback has completed**, and `inconsistent .env` for the rest), the ID check of `WARDENLENS_TAG_PREVIOUS` passes, **the from image (`WARDENLENS_IMAGE_ID`, the one whose binary runs `diff` and `restore`) still exists by ID** (`docker image inspect`; checked here, so a pruned image stops the script before production is down and not after), **and `WARDENLENS_SNAPSHOT_PREVIOUS` is set, is a single component and names a complete directory strictly inside the snapshot parent** (checked here for the same reason); then it sweeps (Hygiene above); (2) stop the project (`docker compose -p wardenlens-prod stop`, which also ends a container that `restart: unless-stopped` keeps restarting) and check that **no container of the project runs**; (3) **one atomic `.env` write**: swap the two sets of variables and **set `WARDENLENS_ROLLBACK_PENDING=<from-tag>,<to-tag>,<snapshot name>`**, leaving `WARDENLENS_PROMOTE_PENDING` exactly as it is (the swap clears nothing); (4) start the previous image (`up -d --no-build --wait --wait-timeout 120`). **If the older image starts and is healthy**, the script runs the **state check** (`state verify-state --since <snapshot name>`, below) and, only if it passes, makes the **final write**, one atomic `.env` write that removes `WARDENLENS_ROLLBACK_PENDING`, `WARDENLENS_PROMOTE_PENDING`, the `_PREVIOUS` pair and `WARDENLENS_SNAPSHOT_PREVIOUS` (state (b); if it fails everything stays and the script exits non-zero), and nothing else happens: the index is kept as it is. **If it does not become healthy**, the container is restarting, so the script (5) **stops the project again and checks that no container of it runs**, and (5a) **checks the cause**: it runs `state open-check` with the **older** binary, which opens the current index **read-only** (the typed read-only open of `wardenlens-index`, `crates/wardenlens-index/src/readonly.rs`) under the same three locks as `diff` (the project is stopped and the script holds `.script.lock`), prints one fixed word and exits 0 only for `ok`: `schema-too-new` (`IndexError::SchemaTooNew`, `migrate.rs:63-66`: ADR 0005 section 5 migrations are forward only and a newer `user_version` is refused, never downgraded), `ok`, `needs-migration`, `needs-recovery`, or `other:<the error variant's name>`. **Only `schema-too-new` leads to (6) to (8).** Any other result exits non-zero, **restores nothing and runs no diff**, names the cause and **leaves both markers set**: `ok` means the older image can read the index and was unhealthy for another reason (a config it refuses, for example `ConfigError::UnknownKey`, `crates/wardenlens-core/src/config/mod.rs:371`, a key or a vault problem), and the message says to read `docker compose -p wardenlens-prod logs` and fix that, then re-run `scripts/rollback`; `needs-recovery` says to re-run as `scripts/rollback --recover-index` (the WAL procedure below); `needs-migration` and `other:` name the variant and point to the manual clear (ii) (no restore is offered for a cause that restoring cannot be shown to cure: a restore that was not needed would throw away every row written since the promotion). (6) runs `state diff --snapshot <dir>` with the **from** image and prints the difference and its **digest**; (7) applies **one rule**. *No difference:* the script prompts on a terminal (with none it exits non-zero and prints `re-run scripts/rollback on a terminal`) and, on yes, runs `state restore --snapshot <dir> --confirmed-diff <digest>` with the same **from** image. *Any difference:* it prints the difference and the digest, **exits non-zero, restores nothing and prompts for nothing**; the operator may re-run `scripts/rollback --accept-restore-loses-security-changes --confirmed-diff <digest>` (a re-run, below), which diffs again and restores only if the digest it computes equals the one given, passing both flags to `state restore`; (8) starts the older image again, and when it is healthy runs the state check and makes the final write. **A re-run while `WARDENLENS_ROLLBACK_PENDING` is set resumes and never swaps again** (the script was killed, step 4 failed, the operator declined the prompt, or the difference needed the flags): it reads from, to and the snapshot name from the marker, refuses as `inconsistent .env` unless `WARDENLENS_TAG` equals `<to>`, `WARDENLENS_TAG_PREVIOUS` equals `<from>`, the snapshot equals `WARDENLENS_SNAPSHOT_PREVIOUS`, it is a complete directory **and `WARDENLENS_PROMOTE_PENDING`, if set, equals `<from>`** (not `WARDENLENS_TAG`: the swap left it naming the never-healthy newer tag), checks both image IDs and that the from image exists, and then, **before anything is started**, runs the **state check**, which must pass; only then does it continue from step (2): stop, check, start the older image, and, if it is not healthy, (5) to (8) with the **from** image. **Why the state check, and what it checks.** A restore that failed after its move-aside leaves the quarantine with the real state and the state directory empty or half placed; `Index::open` then **creates** a missing `index.db` (`open_private_file` creates a missing file, `crates/wardenlens-fsutil/src/private_file.rs:145-153`, through `open_registered`, `crates/wardenlens-index/src/registry.rs:136-140`), `serve` starts with no cameras (`serve.rs:222-224`), and `/api/v1/health` is `ok` whatever the state (`crates/wardenlens-api/src/routes.rs:26-28`), so the older image would come up healthy on an empty index and a health check would clear the markers over an orphaned quarantine. `wardenlens state verify-state --since <snapshot name>` (run as the uid on the host with the **from** binary; it opens nothing, it `fstatat`s with no-follow) therefore refuses, naming what it found and the manual clear (ii), **unless (a) `index.db` and `vault.db` are both present in the state directory as regular files with a link count of one, and (b) every `quarantine-<UTC yyyymmddThhmmssZ>-*` directory in the snapshot parent whose timestamp is later than the timestamp in the marker's snapshot name holds `restore-complete`** (a restore that finished, step 6 of restore). A quarantine whose name does not parse is treated as later (fail safe). The snapshot was written before the rollback began, so a quarantine of this rollback is later than it; **residual, stated:** a clock stepped backwards between the snapshot and the restore would hide one. The check runs **at the start of every resume, before the older image is started**, and **again before every final write** (first run and resume alike). A resume after a restore that **completed** (its quarantine holds `restore-complete`, the files are the snapshot's older schema) passes the check and starts the older image, which is healthy and ends in the final write; if it is not healthy, the cause check reports it, and if the script reaches the diff the from image's read-only open of the restored files is refused as `NeedsMigration` (`readonly.rs:236-237`), which the script names, saying the restore is done and not to repeat it and pointing to the manual clear (ii). Because the marker and not the order of the variables says which image is newer, a re-run can never "roll forward" to the newer image, **and after the final write there is no previous image recorded, so a further `scripts/rollback` refuses with the fixed message of step (1) and cannot swap to the release that was rolled back from**. While the marker is set `scripts/promote` refuses (above), so a promote cannot snapshot the already migrated state and replace the real pre-promote snapshot. Restoring the snapshot is the only way back from a refused index, and **exactly the directory named by `WARDENLENS_SNAPSHOT_PREVIOUS` is restored** (rollback refuses without it, or if it is not a complete directory strictly inside the snapshot parent; it never picks "the newest for the tag", because several `<tag>-<timestamp>` directories can exist), and **the command never does it by
  itself when anything security-relevant changed since the promotion**:
  - Before any restore it runs a read-only comparison (`wardenlens state diff --snapshot <dir>`, by the **newer** image, which opens
    the current index read-only (without migrating or writing; the current vault through a private copy, below) and the snapshot **only through a private copy**: the snapshot's files are copied into a
    fresh 0700 temporary directory **under the snapshot parent** (`<parent>/.diff-<UTC yyyymmddThhmmssZ>-<random>/`, never `/tmp`; the snapshot parent is outside every backup set, Owner action 3, so no copy of a snapshot's contents, passwords included, leaves it) and **migrated forward there by the newer binary** (the copy is private and removed at the end, so migrating it writes nothing that anyone else reads or that outlives the command; this is necessary because the read-only opener refuses an older schema as `NeedsMigration`, `crates/wardenlens-index/src/readonly.rs:18-20` and `:236-237`, and a non-empty `-wal` with no `-shm` as `NeedsRecovery`, `:21-22`, and a snapshot is always one or more schema versions behind the files of the newer image), then opened read-only for the comparison, so the snapshot directory gets no `-shm`, `-wal` or any other new or changed
    file (SQLite's `immutable` mode alone is not used because it ignores a `-wal`); the copy is removed at the end. **The current index** is opened read-only and is not migrated; if it needs WAL recovery (`NeedsRecovery`) the diff **refuses with the named error `current index needs recovery`**, exits non-zero and changes nothing. **The procedure is a #329 subcommand, not `serve`:** `wardenlens state recover` opens the current index **read-write** under the same three locks and the holder check (so the project must be stopped and nothing else may hold it), lets SQLite recover the WAL and checkpoint it (`PRAGMA wal_checkpoint(TRUNCATE)`), and exits; it opens no socket, starts no service and migrates nothing it was not already going to open (it is run with the **from** image's binary, whose schema is the index's, so it migrates nothing). The script offers it only as the operator's explicit act: the refusal message prints `scripts/rollback --recover-index`, which runs `state recover` on the host as the service uid with the from binary (the deploy paths of `docs/deploy.md:101-111`, **never a container and never `serve`**, which would put the newer image's API back on the network) and then continues with the diff. **The current vault is not opened where it lives.** The diff copies the current `vault.db` (and a `vault.db-journal` if there is one) into its own `.diff-*` directory **while it holds the three locks and after the holder check**, and reads that copy, never `Vault::open` on the live path: `Vault::open` is a read-write open (`crates/wardenlens-vault/src/store.rs:175-250`: it takes the file read-write, sets its journal mode and `secure_delete`, and rolls a hot journal back) and it first sweeps the stale scratch directories of other pids in the vault's directory on the assumption of **one pid namespace** (`store.rs:187`, `crates/wardenlens-fsutil/src/probe.rs:113-119`), so on the live files a "read-only" diff could write the vault and remove a scratch directory of a process in another namespace; the copy lives in the diff's own private directory, which holds nothing else. **Rows that have no fingerprint column in the snapshot** get one from the migration: the migration of the `state` task back-fills `row_version INTEGER NOT NULL DEFAULT 1` on every row of the tables that get one, so a pre-migration row reads 1 in the migrated copy and in the files the newer image migrated at its first start, and a row written since reads higher and is reported. **Test:** the snapshot directory's listing and the sha256 of every file are identical before and after a diff, including a snapshot that has a `-wal`) over: **users** (added, removed, disabled or enabled, role changed, **password changed**: `password_changed_at` differs; and, as its **own line**, **`password hash re-encoded or changed`**: the hash differs and `password_changed_at` is equal, which is what the login rehash of `sql.rs:214-218` (ADR 0009 section 5.2) produces and what a change made within the same millisecond would also produce, and which the diff **cannot tell apart without the password**), **sessions** (revoked or logged out since; **a session that is already past its absolute expiry or its idle limit at the time of the diff is left out on both sides**, using the diff's own clock and the limits of the config the service runs with, because the prune of `sql.rs:253-254` removes such rows on the service's next sweep and they are not a change anyone made), **API tokens** (created, revoked, **role changed**), the
    **CSRF key** (rotated), the vault **`keycheck`** (the key was rekeyed, ADR 0006 `vault rekey`) and **vault entries** (camera credentials added, changed or removed; ids and kinds only). It prints each
    difference by category and id, **never a hash, key or secret**. **`password hash re-encoded or changed` counts as a security difference** (it fails safe: it makes the diff non-empty, so restore needs the flags and the digest, like any other), **and the ADR does not claim that the old password comes back**: for a pure rehash the snapshot's hash still verifies the same password, but nothing here can check that without the password, so the line says only that the stored hash would revert to the snapshot's. **The diff the operator confirms is the diff restore acts on.** `state diff` has **restore's precondition** (the script checks that no container of the project runs), takes the same three locks and the holder check as restore (so the read of the current files is not torn), **deletes its `.diff-*` directory on every exit** (Hygiene above) and prints, last, a **digest**. **Digest encoding, exactly:** the differences are the tuples `[category, id, kind, fingerprint]`, four JSON strings (`kind` is the category's fixed change word; `password-hash-reencoded` for the line above), sorted by the four strings compared bytewise (UTF-8) in that order; the digest is the lowercase hex sha256 of the **compact JSON** of that array (no whitespace, UTF-8); no difference gives `[]`. **The fingerprint** is a non-secret per-row value that changes on every write of the row, so a **second change of the same kind** to the same row (a token's role changed again, a password changed again) changes the digest. Per category: **users** a `row_version` column (migration 006 has no `updated_at`, and `password_changed_at_ms` moves only with the password), back-filled to 1 by the migration and incremented by every write of the row except `preferences`; **sessions** `created_at_ms` (a session is only created or deleted by what the diff reports; `last_seen_ms` is not used, it moves with every request); a session has no printable identifier (its key is a digest, which is never printed), so it is **identified, in the printout and as the `id` of the tuple, by the user id and `created_at_ms`** (`<user id>@<created_at_ms>`), never by the digest; **API tokens** a `row_version` column, incremented by a revoke and by a role change but not by `last_used_at_ms`; **CSRF key** a `row_version` on `auth_keys`, incremented by a rotation; **vault `keycheck`** the sha256 of the stored sealed `keycheck` value (ciphertext; used only inside the digest input, never printed); **vault entries** the sha256 of the stored sealed record (`entries.record`, `crates/wardenlens-vault/src/store.rs:716`; ciphertext, used only inside the digest input and never printed, as for `keycheck`; `entries.updated_at` is whole seconds and two writes in one second would not differ). The `row_version` columns are added by the migration of the `state` task (append-only, ADR 0005 section 5); no fingerprint is ever printed. `state restore` takes its locks, **recomputes the diff under them with the same (newer) image**, and **refuses, moving nothing,** if the result differs from the digest it was given (`--confirmed-diff <digest>`). A revoke, a role change, a token created, or a second change of the same row between the diff and the restore therefore stops the restore and the operator diffs again; it is never silently undone. The explicit flag `--accept-restore-loses-security-changes` applies to the confirmed digest only.
  - **No difference:** the script prompts (rollback step 7), and on yes the command restores (above) and starts the previous image once; on no, or with no terminal (it then prints `re-run scripts/rollback on a terminal`), it exits non-zero and the marker stays. **What this loses, and the command prints:**
    sessions created since (users log in again), **events**, **camera-table changes** (cameras added, edited or removed, stream roles,
    display names), preferences, token `last_used` and any other row written since the promotion; recordings are unaffected (below).
  - **Any difference:** it exits non-zero, restores nothing, **prompts for nothing**, and prints the list and what restoring would undo (a revoked token and a
    revoked session come back to life, a changed or reset password reverts, a re-encoded or changed password hash reverts to the snapshot's (which verifies the old password, not necessarily the current one), a removed or demoted user returns, a rotated CSRF key
    reverts, camera credentials added or rotated since the promotion vanish from the vault, a token's role reverts). The operator may
    proceed only by re-running with `--accept-restore-loses-security-changes --confirmed-diff <digest>` (the digest printed), and must then redo each listed change by hand (revoke,
    reset, re-enter credentials).
  - **A rekey since the snapshot (ADR 0006 rotation).** `vault rekey` re-seals every entry and the `keycheck` under a new key and replaces
    the key file, which is **not** in the snapshot. A restored `vault.db` is sealed with the *old* key and **the current key cannot
    open it**. `state diff` detects this read-only (it tries the snapshot's `keycheck` with the current key; a failure is reported as
    "vault key rotated since the snapshot", no key material printed). This difference is **not** covered by
    `--accept-restore-loses-security-changes`: the restore refuses, **even with both flags and a matching digest**, until the operator has put the old key file back (from the
    operator's own key backup, outside the snapshot parent) or has decided to re-enter every camera credential into a fresh vault (a rekey-only difference therefore never reaches a restore).
  - Recordings are never touched: files are the truth and the reconciliation walk adopts what a restored index lacks (ADR 0005
    section 9).
- **Staging is disposable.** `scripts/staging-reset` stops staging and deletes only its own recordings and state; it resolves real
  paths and refuses any path not strictly inside `/srv/wardenlens-staging/` (component comparison, as in Decision 2), and refuses a
  symlink anywhere on the path.

### 9. What the tooling test (#329) asserts, as a list

`docker compose config` (no daemon) succeeds for both files (the staging one with `--env-file deploy/staging/.env`) **and fails for the staging file
when only a production `.env` is present**; **every host
source of the staging file** (bind `source`, `secrets.*.file`, `env_file`) after interpolation is **inside** `/srv/wardenlens-staging` or
`/etc/wardenlens-staging` by component comparison (an allowlist; the `/srv/wardenlens-staging` prefix case included; rows for `/srv`, `/`,
`/var/run/docker.sock` and a `..` component fail) and is no archive; production's `restream` address variable is written `${WARDENLENS_RESTREAM_IP:?...}` too; every host path, uid and
address variable in the staging file is written `${VAR:?...}` with no default, and `compose config` **without** the env file fails;
the resolved `user` of the two files differs (`10001:10001` against `10002:10002`) and no staging variable name equals a production one; the two certificates' SAN sets do not overlap and each `allowed_origins` names only its own
instance's host; the token and pin are directory mounts; neither file has a `latest` or `local` tag or a default for its tag variable;
the project names, ports (`443` and `8443` on each instance's own LAN address variable), the `restream` network (`external`, one fixed address each),
`mem_limit` and `oom_score_adj` match the tables above; the hardening keys of Decision 1 are identical in both files; the staging file
publishes no port other than `8443`; the staging file requests no GPU device.
**Change note, #559 (2026-12-07), after the round-5 findings of #279 and the round-1 findings of #559:** (1) promote no longer inspects health; it writes `WARDENLENS_PROMOTE_PENDING=<tag>` in step 4, clears it only after a healthy step 5, and refuses while it is set (a healthy-then-broken release can be fixed forward with a new tag), and the first promote (no `WARDENLENS_TAG` in `.env`) runs with no previous image and no snapshot; (2) `state snapshot` takes the same holder check as restore and holds the `index.db` `flock`, with a second check before the rename; (3) the holder check is a `/proc` scan by the subcommand that identifies files by `(st_dev, st_ino)` (not by path), runs on the host only, and the `sudo fuser` rule and its sudoers need are removed; root and non-wardenlens programs are an accepted limit; (4) `state diff` has restore's precondition, takes the locks and the holder check, prints a digest of canonical JSON tuples with a per-row fingerprint, and restore re-diffs under its locks against the confirmed digest; **diff and restore both run with the image that wrote the current files (the newer one)**, and `scripts/rollback`'s flow is spelled out; the private copy lives under the snapshot parent; (5) the vault lock is taken on the host key directory by restore, snapshot, diff and every vault write; (6) `state prune` takes no state lock but the script lock, keeps the two newest by timestamp and the named one; (7) the two lock-file names are final, `crates/wardenlens-api/src/live/mod.rs:466`, and the provenance line lists rounds 2 to 5. Follow-up #569 (the openers take `wardenlens.lock`) closes the opener windows; the holder check then stays as a second line of defence. **Round 3 (2026-12-07):** (8) rollback writes its own marker, `WARDENLENS_ROLLBACK_PENDING` (from tag, to tag, snapshot), in the same atomic `.env` write as the swap, checks `WARDENLENS_SNAPSHOT_PREVIOUS` first, resumes on a re-run without swapping again, always diffs and restores with the from (newer) image, and clears both markers only after the older image is healthy; promote refuses while it is set; the markers, the consistent `.env` states and the three manual clears are defined once; the first promote runs only with every variable absent; (9) one rule at the prompt: no difference prompts, any difference exits non-zero unless re-run with both flags and the digest; (10) the diff migrates its private copy of the snapshot forward, and refuses with a named error when the current files need recovery; row fingerprints are back-filled by the migration; the vault entry fingerprint is the sha256 of the sealed record and a session is identified by user id and `created_at_ms`; (11) the unlocked-writer list includes `user add`, `passwd`, `disable`, `delete`, `set-role` and `camera set` (and #569); vault writes are host-only; a concurrent `Index::open` makes a snapshot refuse; (12) promote runs `state snapshot` and `state prune` with the current image's binary, extracted by image ID into a root-owned directory outside the snapshot parent; `.script.lock` lives in a root-owned directory, opened without `O_CREAT`, and every writing `state` subcommand (`prune` included) takes it; snapshot and restore require `index.db` and `vault.db`; (13) the holder check compares all four `Uid:` fields. **Round 4 (2026-12-07):** (14) while `WARDENLENS_ROLLBACK_PENDING` is set, `WARDENLENS_PROMOTE_PENDING` (if set) equals `<from>` (= `WARDENLENS_TAG_PREVIOUS`), without it `WARDENLENS_TAG`, and both scripts check the rollback marker before the consistency check, so a rollback can resume after a never-healthy promote; (15) the final write of a rollback also removes the `_PREVIOUS` pair and `WARDENLENS_SNAPSHOT_PREVIOUS` (state (b)), so a second rollback refuses with `no previous image is recorded; there is nothing to roll back to` and can never swap forward; (16) a rekey-only difference refuses even with both flags and a matching digest until the old key is back; (17) resume and every final write run `state verify-state --since` (both files present, no quarantine newer than the snapshot without `restore-complete`), which a restore writes as its last act, so a health check on an empty, auto-created index can no longer clear the markers; (18) the diff and the restore are offered only when the older binary's read-only open (`state open-check`) reports `schema-too-new`; any other unhealthy start exits non-zero naming the cause and leaves the markers; (19) snapshot hygiene: a free-space check, deletion of its own `.incomplete-*`, a diff that deletes its `.diff-*`, and a sweep under `.script.lock` (`state prune --sweep-only`, the scripts' `bin.*` directories); (20) diff false positives: sessions already expired or idle are excluded and a hash that differs with an equal `password_changed_at` is its own line, `password hash re-encoded or changed`, which still counts as a security difference (no claim that passwords revert); (21) the diff reads the current vault through its own private copy (`Vault::open` is read-write and its sweep assumes one pid namespace); (22) WAL recovery is `state recover` (host, service uid, locks, no network) through `scripts/rollback --recover-index`, never `serve`; (23) `.script.lock` is mode 0640 `root:<service gid>`, the hot-root lock path comes from `WARDENLENS_HOT_HOST` (real path), `camera remove` is in the vault-writer lists and #569, citations `serve.rs:180` and `:191-194`, the blocked `Index::open` "fails with `Busy`, or completes only after the copy" (`open.rs:999` to `:1038`), the from image is checked before production is stopped, and the no-terminal message is `re-run scripts/rollback on a terminal`.

**Promotion tests (#329, with the `state` tasks):** `promote` of the tag already in `WARDENLENS_TAG` is refused with the fixed message and changes no file; `.env` after a promote holds `WARDENLENS_SNAPSHOT_PREVIOUS` equal to the directory written and `WARDENLENS_PROMOTE_PENDING` equal to the new tag until step 5 is healthy, and holds no `WARDENLENS_PROMOTE_PENDING` after (mutation: do not clear it; do not write it); with several `<tag>-<timestamp>` directories for one tag, `rollback` restores exactly the named one; `state prune` never removes the named directory (including when it is older than the two newest); **`state prune` keeps the two newest by timestamp, not by name** (a table with names whose name order and time order disagree: `v1.10.0-<newer>` against `v1.9.0-<older>`, and `v2.0.0-<older>` against `v1.0.0-<newer>`; mutation: sort by name; the diff private copies `.diff-*` and the `.incomplete-*` directories are removed); **`state prune` takes the script lock and no state lock** (it succeeds while a fake `serve` holds `wardenlens.lock` and a fake process holds `index.db` open; it refuses while another process holds `.script.lock`, and succeeds when a script hands it the held descriptor with `--script-lock-fd`; a descriptor that is another file is refused; mutations: take the state locks, killed by the first row; skip the script lock, killed by the held-lock row; accept any descriptor, killed by the other-file row); **a re-run after a failed step 5** (a simulated step-5 failure leaves `WARDENLENS_PROMOTE_PENDING` set and production unhealthy on the new image; `scripts/promote <another valid tag>` is refused with the fixed pending message, `.env` is byte-identical, `_PREVIOUS` and `WARDENLENS_SNAPSHOT_PREVIOUS` still name the old tag and its snapshot, no snapshot directory was written and nothing was stopped; mutation: ignore the marker, which makes this test fail by moving the broken tag into `_PREVIOUS`); **fix forward after a healthy promote** (promote `v2`, step 5 healthy, the container then breaks, `scripts/promote v3` is accepted: the marker was cleared; mutation: never clear it); `scripts/rollback` clears both markers, the `_PREVIOUS` pair and `WARDENLENS_SNAPSHOT_PREVIOUS`, in its final write only, after the older image is healthy and the state check has passed (mutations: leave the markers, which makes the next promote refuse after a rollback; clear at the swap, killed by the marker rows below; leave the `_PREVIOUS` pair, killed by row (8)); **a manual clear** of the marker after a repair lets promote run (the documented step in `docs/deploy.md`); a re-run after a failed step 2 to 4 (old image restarted, healthy, no marker written because the `.env` write is the last of them) is accepted; **the first promote** (a `.env` in state (a): none of the variables, and no running project) runs: it stops nothing, writes no snapshot, records no `_PREVIOUS` and no `WARDENLENS_SNAPSHOT_PREVIOUS`, writes `WARDENLENS_TAG`, `WARDENLENS_IMAGE_ID` and the marker, and a healthy step 5 clears it; **`scripts/rollback` after the first promote** (state (b)) refuses with the fixed message `no previous image is recorded; there is nothing to roll back to`, changing nothing (mutation: treat the missing variable as empty and run), and a **second promote then records the first as `_PREVIOUS` with a snapshot** so rollback works; the fixed equal-tag message does not contain "a new tag"; **restore refuses on a diff digest that differs** (a token revoked between `state diff` and `state restore` changes nothing and exits non-zero; mutation: skip the re-diff); **a second change of the same kind changes the digest** (a table: role of token `t1` changed from viewer to admin, then the same token's role changed again after the confirmation, a user's password changed a second time, a vault entry rewritten a second time, each with the same `[category, id, kind]` and a different fingerprint; the digests differ and restore refuses; mutation: drop the fingerprint from the digest input); **the digest is canonical** (the same differences listed in another order, or read by a second run, give the same digest; a fixed vector of the compact JSON bytes and its sha256 is pinned in the test); **diff and restore run with the newer image** (the fake `docker` of the test records the image ID each `state diff` and `state restore` invocation was taken from: before the swap `WARDENLENS_IMAGE_ID`, after it `WARDENLENS_IMAGE_ID_PREVIOUS`; mutation: restore runs with the older image, which the test fails on the recorded ID); **rollback's flow** (a fake older image that refuses the index: the script stops the restarting container, `state diff` is run with the from image and printed with its digest; with no difference it prompts and restores only on yes, with `state restore --confirmed-diff <digest>` and the digest printed, then the older image is started again and the final write is made; with a difference it exits non-zero without a prompt and restores nothing; a fake older image that starts: no diff, no restore, one final write); `state diff` refuses while a container of the project runs, like restore (mutation: drop the precondition); `rollback` without the variable, or with a name that is not a single component or not a complete directory, refuses. Each is mutation-checked (drop the equality check, restore the newest, prune the named one).

**Marker, rollback and diff rows (#329, added by round 3 of #559):** (1) **a failed rollback start and a declined diff, from a never-healthy promote** (promote `<from>` with step 5 failing, so `WARDENLENS_PROMOTE_PENDING=<from>` stays set; then `scripts/rollback` with a fake older image whose read-only open says `schema-too-new`, a diff with no difference, the operator answers no): `.env` holds the swapped tags (`WARDENLENS_TAG=<to>`), `WARDENLENS_ROLLBACK_PENDING=<from>,<to>,<snapshot>` and `WARDENLENS_PROMOTE_PENDING=<from>` unchanged, production is stopped. Then (a) `scripts/rollback` again **resumes**: `.env` is not swapped again (`WARDENLENS_TAG` still equals `<to>`), the diff and any restore run with the **from** image (the fake `docker` records the image ID), and, although `WARDENLENS_PROMOTE_PENDING` (`<from>`) now differs from `WARDENLENS_TAG` (`<to>`), the resume is **accepted** and not refused as inconsistent, and the final write removes both markers once the older image is healthy; (b) `scripts/promote <valid tag>` refuses with the rollback-pending message, `.env` byte-identical, no snapshot directory written. Mutations: **clear the marker at the swap** (killed by (b) and by the byte-compare of the marker after the swap), swap again on resume (killed by (a)), take the image from the "previous" variables on resume (killed by the recorded image ID in (a)), clear only the rollback marker in the final write (killed: `WARDENLENS_PROMOTE_PENDING` remains); **compare `WARDENLENS_PROMOTE_PENDING` with `WARDENLENS_TAG` while the rollback marker is set** (killed by (a): every resume refuses); check the consistency before the rollback marker in promote (killed by (b): the message is `inconsistent .env`, not the rollback-pending one); (2) rollback with no `WARDENLENS_SNAPSHOT_PREVIOUS`, or one that names an incomplete directory, refuses **before** stopping anything (the fake `docker` records no `stop`; mutation: check only when a restore is needed); (3) **one rule at the prompt:** a table of {no difference, a token role change, a rekey only} by {terminal, no terminal}: no difference with a terminal prompts and a yes restores, with no terminal it exits non-zero printing `re-run scripts/rollback on a terminal`; any difference never prompts, exits non-zero, restores nothing, and restores only when re-run with both flags and a matching digest (a different digest refuses); **except a rekey: the rekey-only row, re-run with both flags and a matching digest, still refuses and restores nothing until the old key file is back** (a further row: the old key is back, then the restore proceeds); mutations: prompt on a difference, killed by the any-difference rows; **the flag covers a rekey**, killed by the rekey-only row with both flags and the digest; (4) **a snapshot one schema version behind** (a snapshot of `user_version` N-1 written by a fake older binary, current files at N): the diff migrates its private copy, reports the right differences, leaves the snapshot directory's listing and sha256s unchanged, and the pre-migration rows read `row_version` 1; current files with a non-empty `-wal` and no `-shm` make the diff refuse with `current index needs recovery`; mutations: compare without migrating (killed by the `NeedsMigration` row), migrate the snapshot in place (killed by the sha256 row); (5) **the `.env` consistency table:** each of {`WARDENLENS_TAG` without `_IMAGE_ID`, one of the `_PREVIOUS` pair alone, `WARDENLENS_SNAPSHOT_PREVIOUS` alone, either marker alone, `WARDENLENS_ROLLBACK_PENDING` in state (a) or (b)} is refused by both scripts as `inconsistent .env`, the file byte-identical and nothing stopped, and states (a), (b) and (c) are accepted, **including both accepted forms of the markers in (c)**: without `WARDENLENS_ROLLBACK_PENDING`, `WARDENLENS_PROMOTE_PENDING` equals `WARDENLENS_TAG` (accepted; `WARDENLENS_PROMOTE_PENDING=<TAG_PREVIOUS>` is refused), and with it, `WARDENLENS_PROMOTE_PENDING` is absent or equals `<from>` = `WARDENLENS_TAG_PREVIOUS` (accepted; equal to `WARDENLENS_TAG` is refused); mutations: compare with `WARDENLENS_TAG` in both forms, killed by the second form's accepted row; accept any value, killed by the refused rows; the first promote runs only from (a) (mutation: treat "no `WARDENLENS_TAG`" as the first promote, killed by the `WARDENLENS_SNAPSHOT_PREVIOUS`-alone row); **a failed first promote** (step 5) makes promote and rollback both refuse, and the manual clear (iii) returns the `.env` to state (a) so that promote runs as a first promote; (6) a session in the diff is printed as `<user id>@<created_at_ms>` and the printout holds no byte of the session digest; a vault entry rewritten twice within one second changes the fingerprint (mutation: use `updated_at`); (7) **the script lock and the binary directory:** `.script.lock` is opened with `O_NOFOLLOW` and no `O_CREAT` (a symlink at its path, or a missing file, refuses); the extracted binary and its directory are root-owned and not under the snapshot parent (a text test: neither script runs `mktemp` under the parent; mutation: add one); `state snapshot` and `state restore` refuse when `index.db` or `vault.db` is absent (one row each, nothing written or moved); a snapshot meeting a held `index.db` `flock` refuses at once and does not wait (mutation: wait).

**Round 4 rows (#329, added by round 4 of #559).** Each has the mutants named; every one is killed by the row it is listed with. (8) **rollback after a completed rollback:** after a full rollback (the older image healthy, the state check passed, the final write made) `.env` is in state (b) with `WARDENLENS_TAG=<to>` and no `_PREVIOUS` pair, no `WARDENLENS_SNAPSHOT_PREVIOUS` and no marker, and a second `scripts/rollback` refuses with `no previous image is recorded; there is nothing to roll back to`, changing nothing and stopping nothing (mutations: leave the `_PREVIOUS` pair in the final write, killed because the second run swaps forward to `<from>`; remove only the markers). (9) **resume safety, a table:** {a restore that failed after its move-aside (`index.db` missing, a quarantine with no `restore-complete`), an opener that created `index.db` between the move-aside and the place (the file is present, the quarantine has no `restore-complete`), `vault.db` missing with `index.db` present, a quarantine whose name does not parse, a restore that completed (both files present, the quarantine holds `restore-complete`), a quarantine older than the snapshot's timestamp with no `restore-complete`}: the first four refuse **before anything is started** (the fake `docker` records no `up`), name the quarantine and the manual clear (ii) and leave both markers; the completed restore resumes, starts the older image and ends in the final write; the older quarantine is ignored; the check also runs before **every** final write (a fake that deletes `index.db` after the older image started: no final write); a resume after a completed restore whose older image is unhealthy and whose diff meets the restored files reports `NeedsMigration`, says the restore is done and names clause (ii). Mutations: skip the presence check; skip the quarantine check; check only before the final write (killed by the no-`up` rows); treat every quarantine as blocking (killed by the completed-restore row); never write `restore-complete` (killed by the completed-restore row); trust `/api/v1/health` alone (killed by the first row, whose fake health is `ok`). (10) **cause check, a table over the `state open-check` word:** `schema-too-new` continues to the diff; `ok` (the fake older image fails on a config it refuses), `needs-migration`, `needs-recovery` and `other:Fs` each exit non-zero naming the cause, run no `diff` and no `restore` (the fake `docker` records none) and leave both markers set, and a re-run resumes; `ok` points to the logs, `needs-recovery` prints `scripts/rollback --recover-index`, the others point to clause (ii). Mutation: treat every unhealthy start as `schema-too-new`, killed by the `ok` row. (11) **hygiene:** a snapshot with a fake `statvfs` that reports less than the sum plus the margin refuses with `not enough free space for the snapshot` and writes nothing (boundary rows at the sum plus margin minus one byte and at the margin exactly); a snapshot that fails after the copy started (the second holder scan) leaves no `.incomplete-*`; a diff leaves no `.diff-*` after a success, a refusal (`current index needs recovery`) and a handled signal; planted stale `.incomplete-*`, `.diff-*` and root-owned `bin.*` directories (and, as controls, a symlink named `.diff-x` and a complete snapshot) are gone after `promote`, `rollback`, `state snapshot`, `state diff`, `state restore` and `state prune --sweep-only` ran, the symlink target and the snapshot are untouched, and the script's own `bin.*` directory is not removed while it is in use; the sweep refuses to run without `.script.lock`. Mutations: no free-space check; the margin dropped; leave the `.incomplete-*`; leave the `.diff-*`; sweep a complete snapshot; follow a symlink; sweep without the lock. (12) **diff false positives, a table:** a session whose `expires_at_ms` has passed and one whose `last_seen_ms` is older than the idle limit, present in the snapshot and gone from the current index, are not reported (the diff's clock is injected; one more row, a session that is live in the snapshot and gone now, is reported); a user whose only change is `password_hash` with an equal `password_changed_at_ms` is reported on its own line `password hash re-encoded or changed`, makes the diff non-empty (the script exits non-zero without the flags) and enters the digest with kind `password-hash-reencoded`; a user whose `password_changed_at_ms` differs is `password changed`. Mutations: do not exclude expired or idle sessions; exclude the rehash line from the diff or from the digest (killed by the non-empty and digest rows). (13) **the diff does not open the live vault:** `vault.db` and its directory are byte-identical (sha256, mtime and listing) before and after a diff, a planted `.wardenlens-probe-<dead pid>` scratch directory next to the live vault is still there afterwards, and the diff's reading of the current vault is from a path under `.diff-*` (a test that records the opened path); mutation: `Vault::open` on the state path, killed by the three checks. (14) **WAL recovery:** current files with a non-empty `-wal` and no `-shm` make the diff refuse `current index needs recovery`; `scripts/rollback --recover-index` runs `state recover` with the from binary, on the host, as the uid, under the three locks, and then the diff succeeds on the same files; `state recover` refuses while a holder or a lock is present; a text test over both scripts: no `docker run`, no `compose run` and no `serve` (mutation: add one, or run it in a container, each killed); a fake `serve` is never started. (15) **small rows:** the installed `.script.lock` is mode 0640 and group-owned by the service gid (a test over the Owner action 3 command and the docs; a different local uid cannot open it, the service uid opens it read-only; mutation: mode 0644); the hot-root lock is taken on the real path of `WARDENLENS_HOT_HOST` from `.env` (a fake `.env` with a symlinked hot host, the lock found on the real path; a container path refused; mutation: take it on the container path); `scripts/rollback` with a pruned from image (the fake `docker image inspect` fails) refuses **before** stopping (no `stop` recorded; mutation: check after the stop); promote with a pruned current image refuses before step 2; **the camera-remove vault open is in the writer list:** a text test that every `Vault::open` caller in `crates/wardenlens-cli/src/commands/` is named in this ADR's writer list and in #569 (mutation: drop `camera remove` from the list).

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
| init segment (informational, not reproduced by the listing) | 669 bytes (printed by the first run) |
| wire overhead (informational, not reproduced) | 0.98 % over the payload (1111 MB against 1100 MB) |
| mux (informational, not reproduced) | 534 ms, 5 345 ns per frame |
| demux | 222 ms, **2 218 ns per frame**, 4 965 MB/s of payload |
| access units byte-identical to the input | **100 000 of 100 000** |
| sync flag equal to the input | 100 000 of 100 000 |
| `tfdt`, duration and sample count as written | 100 000 of 100 000 |
| `avcC` payload recovered (informational, not reproduced) | 22 bytes (SPS 7 + PPS 4 + 11 of structure) |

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
- Staging has its own host name, certificate, uid and env file; the two instances share a LAN address but no cookie, key or path.
- The current compose project is renamed; the live deployment migrates by the owner (Owner actions).
- Rollback restores the index snapshot only when the older image refuses the newer schema **and** nothing security-relevant changed since
  the promotion, or a human passes the explicit flag (Decision 8).
- A restreamed camera in staging runs no driver, so driver features are only exercised on `direct` cameras (open risk 4).

## Open risks

1. **Staging is less trusted than production and is a web origin on the same machine.** What a compromised staging can do:
   (a) with the viewer token, read production's cameras, recordings and events and take its share of the clip, download and event-socket
   caps (a viewer token **cannot** write preferences: `PUT /me/preferences` needs a session, ADR 0009 route table); (b) through its **own
   login**, anyone who knows a staging password reaches up to 24 h of the same video (staging holds a copy of the live path), so staging
   passwords are a second way in: **the runbook says staging users are a subset of production's users and never share a password with
   production**; (c) **set cookies for a parent domain**: a page on a subdomain of production's host name can set `Domain=<parent>`
   cookies that the browser sends to production, which can exceed the 4096-byte or 64-pair reading limit of ADR 0009 section 3.3 and make
   every production request "no credential" (a lockout of the owner until the cookies are cleared; the `__Host-` session cookie itself
   cannot be overwritten that way). The staging host name therefore **must not be a subdomain of production's** (Decision 2); two
   names under one private parent zone that browsers accept cookies for (for example both under `home.example`) still share that
   exposure, which is a **stated residual** whose cure is clearing the site's cookies. (With a shared host name the impact would have
   been **production admin**, through the cookie leak of ADR 0009 risk 8; the separate host name, certificate and uid of Decision 2
   remove that, so they are decisions and not options.) **The barrier against a compromised staging page acting on production is production's `Origin` check and CSRF header, not `SameSite`** (the two names may be one site, so `SameSite` is not relied on, Decision 2). Follow-up: a token scope narrower than a role (one of the follow-up tickets filed when this ADR merges).
2. **One token means at most `live.max_streams_per_principal` (16) staging streams.** A site with more restreamed streams needs
   several tokens and a list in the config; not in v1.
3. **No measurement of TLS, h1 framing or a real reconnect storm** was made (Measurements). The 180 s budget and the 5 s retry cap are
   the supervisor's existing values, and the 15 s connect timeout for the first `stream=sub` request is derived from ADR 0008's 8 s, not measured; a production restart under the restream is the acceptance test of #328.
4. **Staging exercises no driver on restreamed cameras** (4). Event features (ADR 0007) are tested in staging only on `direct` cameras
   and then add the camera sessions this ADR avoided. A staging-side event source from analysis (Phase 3) is the real answer.
5. **A rotated production certificate breaks staging until the deploy hook copies it** (`restream_pin_mismatch`, retried; recovers on
   the next attempt after the copy, with no restart or recreate because the pin is a directory mount). The operator calendar is the
   same as for expiry (ADR 0009 open risk 3).
6. **A rollback that restores the snapshot undoes security changes** made since the promotion: users added, removed, demoted or with a
   changed password, revoked sessions and tokens, a rotated CSRF key, and **camera credentials added or rotated in the vault**. The
   command refuses to restore on any such difference and prints it; only the explicit flag proceeds, and the operator must redo every
   change (Decision 8). A revocation list outside the index would remove the risk and is not proposed here.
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
  **minimum mode `privacy`**, peer classes **loopback, RFC 1918, unique-local and link-local only, the Tailscale ranges excluded** (enforced at config load by
  `restream.upstream`, in every mode), owner crate `wardenlens-restream` (ticket #328). The choke point's `Connector` port must be usable
  with a vetted IP literal and no DNS. If it is not in the tree when #328 lands, #328 connects through the plain `TcpStream` after the
  config-time class check and a follow-up replaces that line with the connector (the row is then true by config check alone).
- **ADR 0015 (#372, Tailscale).** Staging (`:8443`) is LAN-only and is not exposed by `tailscale serve` unless the owner adds it; the
  bind-rules table need not carry a staging row.
- **ADR 0012 (#278, on its branch).** Two additions to section 9.1 and 11: `cameras.allow_changes = true` is a config error when
  `service.environment = "staging"`, and every `cameras.lent` id must be in `restream.direct`. Neither changes production.
- **ADR 0016 and ADR 0004 section 8 (owner ruling, 2026-12-06).** "Extend R2 to restream": ADR 0016 section 3, ruling R2, is amended so
  `wardenlens-restream` may depend on `wardenlens-tls` (pinned connector and opaque types only, no new verifier code). The amendment is
  written into ADR 0016 (header line, the R2 text and the crate-map row) and into ADR 0004 section 8 (the `tls` row and the paragraph
  below the diagram). Recorded as an owner ruling, not as an owner action.
- **ADR 0009.** No change; section 3.3 already cites this ADR for the cookie name. A line in its header records that this ADR consumes
  sections 3.3, 6.4 and 8.
- **ADR 0008.** No change to the endpoint. The restream row of its Downstream table is now specified by this ADR (3.2 to 3.6); the
  `wlnd` handling there is the one used here.

## Owner actions

None is needed for the ADR. Before the first staging instance runs (for tickets #329 and #330, nothing here is executed by an agent):

1. **Take the live deployment down under its old project name** (`docker compose -p wardenlens down`) before the renamed
   `wardenlens-prod` project starts, and migrate it to TLS as ADR 0009 section 8.8 already requires (this ADR adds no new migration). The old project has no `WARDENLENS_TAG`, `WARDENLENS_IMAGE_ID` or snapshot recorded, so the **first** `scripts/promote` after this action is a first promote (Decision 8): it has no previous image to record, `scripts/rollback` refuses until a second promote has succeeded, and the owner keeps the old image and a copy of the state directory by hand for that first interval (the scripts record neither).
2. **Create the restream network once:** `docker network create --internal --subnet <an unused RFC 1918 /29> wardenlens-restream`, and
   put two addresses from it in the two env files.
3. **Create the snapshot parent** `/srv/wardenlens/state-snapshots` (mode 0700, owned by production's service uid, on the same filesystem as
   `/srv/wardenlens/state`; the promote and restore scripts check owner, mode and `st_dev`). **Create the script directory** `/var/lib/wardenlens-scripts` (owned by root, mode 0755) holding the lock file `.script.lock` (**owned by root with the service gid as group, mode 0640**: `install -m 0640 -o root -g <WARDENLENS_GID> /dev/null /var/lib/wardenlens-scripts/.script.lock`, so the service uid can open it read-only and no other local user can open it) and, while a script runs, the scripts' root-owned `bin.*` directories (`mktemp -d`): the scripts and the `state` subcommands open the lock with `O_NOFOLLOW` and no `O_CREAT`.
   **Create the staging directories** (`/srv/wardenlens-staging/{recordings,state}`,
   `/etc/wardenlens-staging/{key,tls,restream-token,restream-pin}`) owned by **staging's own uid:gid** (`10002:10002`) with the modes of
   `docs/deploy.md`; add a DNS or hosts entry for `nvr-staging.example` (the same LAN address); generate staging's own vault key and its
   TLS pair with **SANs for the staging name only** (ADR 0009 Appendix A recipe, same CA is fine, no shared names).
4. **Mint the restream token on production** (`wardenlens token create --name <label> --role viewer`), write it to the staging
   token file (`restream-token/token`) with mode 0400 owned by uid 10002, and copy production's certificate to
   `restream-pin/production-leaf.pem` **owned by staging's uid (`WARDENLENS_STAGING_UID`), mode 0400 or 0600** (the loader checks owner and
   mode like the key files); re-copy after every certificate renewal by writing a new file in that directory and renaming it over the
   old one (the deploy hook does exactly that, as that uid), so the running container sees it on its next attempt.
5. **Approve the ADR 0005 amendment** (optional archive, `hot_max_bytes`, `hot_retention_secs`) and the two ADR 0012 additions above.
   (The extension of ADR 0016 R2 is already approved, 2026-12-06.)
6. **Decide the registry and the build trigger** for the staging image (human CI work, Phase 3); until then the owner builds locally.

## Downstream tasks

(Proposed; numbers are assigned when the tickets are created. Each carries "Amended by ADR 0013".)

| task | what this ADR fixes for it |
|---|---|
| core: `[restream]` config, `RestreamError`, reason codes, `Upstream` port, the address-class check, `allow_changes` and `lent` rules (**filed before #329**) | Decision 4 and 5 tables; one test and one mutation-check per refusal; production refuses `[restream]` |
| core + api + ui: **reason code on the connection state** | a bounded reason code (the codes of 3.6, a closed set) on the camera connection state, carried to notices, the `GET /api/v1/cameras/{id}` JSON (OpenAPI regenerated), and the events socket, and logged by the restream source; `error_kind` stays as the coarse value; one test per code through each destination; **the restream source's own log line exists before this task lands** (3.6) |
| core: `LiveBoxReader`, `avcc_param_sets`, `LIVE_*` constants | 3.5 table (including the `mdat` length and tiling checks) and the drift tests; a refusal test per size (0, 1, 2 to 7, over the bound), order violation, second `moov`, `wlnd` size and code, trailing byte after `wlnd`; proptest: arbitrary bytes never panic and buffering stays under one box; an `mfhd` gap and a `tfdt` jump are each `Protocol` (3.5) |
| ingest: **restream source (#328)** | `RestreamSource` as in 3.5 and 3.6; the three obligations of ADR 0016 section 4a at restream level; a 401 maps to `Auth`; a dropped connection reconnects with the supervisor's `Backoff`; SPS change on reconnect delivers `params` with `discontinuity`; no real clock, sleep or network in tests (TEST-5) |
| restream: HTTPS adapter crate | 3.2 and 3.3: request shape, header and size checks, the file reads at every attempt (owner, symlink, size), IP-literal only, no redirect, no proxy; a fake peer counts bytes (a pin mismatch sends none) |
| core + index: optional archive, `hot_max_bytes`, `hot_retention_secs` | Decision 7; planner order; one test per rule including "the floor wins", the overshoot bound, refusal with an archive; status `archive: "disabled"` |
| cli: camera export and import | Decision 6; no credential reference, no user data; round trip test |
| cli: wiring | one source per restreamed camera; no driver, discovery or vendor session for it; staging `SubSessionControl` over the restream |
| api + ui: environment badge, `source` field | Decision 4 last bullets; the screenshot harness covers the badge at 360, 768, 1280, 1920 and 2560 px |
| cli: `state snapshot`, `state prune`, `state restore`, `state diff` | Decision 8: uid-run **on the host only** (setpriv, a binary taken from the image by ID), no-follow, regular files only, write-new-and-rename, the `.incomplete-` then rename naming, `state prune` (the script lock only, inside the parent only, by timestamp), the security diff categories (including token role and `keycheck`), the digest (canonical JSON of `[category, id, kind, fingerprint]`), the explicit flag (which does not cover a rekey), the move-aside restore with quarantine, all three locks and the holder check by `(st_dev, st_ino)` for restore, snapshot **and diff** (and the container-free precondition for restore and diff), the equal-tag refusal and the pending marker of promote (`WARDENLENS_PROMOTE_PENDING`), the rollback marker (`WARDENLENS_ROLLBACK_PENDING`: written with the swap, cleared only after the older image is healthy, resumed by a re-run, refused by promote), the consistent `.env` states, the first promote (only with every variable absent), `WARDENLENS_SNAPSHOT_PREVIOUS` (written by promote, restored exactly by rollback, never pruned), the immutable private-copy `state diff` under the snapshot parent (migrated forward there; a refusal for current files that need recovery), diff and restore both run with the newer image, restore's re-diff against the confirmed digest, the snapshot's `index.db` `flock` and its second holder check, the one vault lock directory, `.script.lock` in the root-owned `/var/lib/wardenlens-scripts` (no `O_CREAT`), the root-owned binary directory, `index.db` and `vault.db` both required by snapshot and restore, `state verify-state --since`, `state open-check` (read-only, by the older binary, one fixed word), `state recover` (read-write open and WAL checkpoint under the locks, no network, run on the host as the service uid), `state prune --sweep-only`, the `restore-complete` file, the free-space check and the cleanup of `.incomplete-*` and `.diff-*` (Hygiene), the diff's private vault copy and its exclusion of expired or idle sessions, the `password hash re-encoded or changed` line (a security difference), and `.script.lock` mode 0640 `root:<service gid>`; tests with a planted stale `-wal`, `-journal`, a hot vault journal, a planted symlink, directory and hard link at every endpoint, a lock holder per lock (state-dir `wardenlens.lock`, hot-root `.wardenlens.lock`, vault key-directory lock) and a holder per file of the five, including a holder through another path or mount namespace |
| deploy (#329) | Decisions 1, 2, 8, 9 (own host name, SAN-overlap check, uids, own project directory and variable names, directory secret mounts, image IDs); `compose.yaml`, `deploy/staging/compose.yaml`, `docker/env.example` and `deploy/staging/env.example`, `docs/deploy.md` (promotion, rollback, staging reset), `scripts/promote`, `scripts/rollback`, `scripts/staging-reset`, the tooling test; shellcheck as CI runs it |
| human: on-host run (#330) | Owner actions 1 to 4 |

## Proposed follow-ups

Both are filed as tickets when this ADR merges (the controller files them; the numbers are not known here):
(follow-up 1) a token scope narrower than a role, such as live video of named cameras only (open risk 1); (follow-up 2) `wardenlens
token create --secret-file <path>`, which writes the plaintext to a new 0600 file and never prints it (so Owner action 4 and #329's
command avoid terminal output). A third, several restream tokens for more than 16 streams (open risk 2), is not filed until needed.

**Follow-up #569 (filed from #559):** every writer takes the state-directory `wardenlens.lock` before it opens the index or the vault, as `serve` does (`crates/wardenlens-cli/src/commands/serve.rs:180`, `:191-194`): `wardenlens token` (`commands/token.rs:152`), `import` (`commands/import.rs:897-898`), `camera add` (`commands/camera/add.rs:259-260`), `camera remove` (`commands/camera.rs:358`, vault at `:364-366`), `camera set` (`commands/camera.rs:333`) and the `user` writers `add`, `passwd`, `disable`, `delete` and `set-role` (`commands/user.rs:184`); `camera add`, `camera remove` and `import` also take the vault `DirLock` on the host key directory (vault writes are host-only; `camera remove` opens `vault.db` at `commands/camera.rs:364-366`). Every opener is then excluded by the same locks `state snapshot` and `state restore` hold, and the torn-snapshot and lost-change windows close. **Until #569 lands the `/proc` holder check of Decision 8 is the only defence against those openers; once it lands, the check stays as a second line of defence** (it is cheap, and a defect in a lock path then fails closed).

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
short. **The mux, wire-overhead, init-size and `avcC` rows come from that first run and are not reproduced by the listing**; the demux and equality rows are. #328 re-measures with the real reader.)
