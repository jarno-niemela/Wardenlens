# 0009. UI authentication, roles, CSRF and mandatory TLS off loopback

- Status: proposed
- Date: 2026-11-29
- Ticket: #275 (epic #17)
- Amends: ADR 0004 section 9 (API authentication, "no roles in v1", "no cookies", "no TLS in v1", the bind rules). ADR 0002 is not
  amended (it records camera protocols and says nothing about the API's own authentication); the back-reference is in ADR 0004 only.
- Owns: cross-ADR rulings R1 (the `Origin` rule and its keys), R6 (`Secure` and HSTS) and the CSRF header of R2. ADR 0007, 0008 and
  0010 cite them. Defers to: ADR 0014 (operating modes, spike #345) and ADR 0015 (Tailscale, spike #372), which are named, not
  decided, here.

Examples use `*.example` / `*.invalid` names and `192.0.2.x` (TEST-NET-1) only; the Tailscale address ranges are named by
reference to ADR 0015 and Tailscale's documentation, never written out (ARCH-7). Crate facts marked "observed" were read from the
local cargo registry cache on 2026-11-29 (`cargo info --offline`, the cached `Cargo.toml`); anything the cache did not hold is
marked "not observed" and is the implementing task's to record. Nothing was written from memory without saying so.

## Context

The web UI (ADR 0010) needs people to log in with a password, stay logged in, and make changes (cameras, vendor accounts,
preferences). ADR 0004 section 9 has only `wl_<id>_<secret>` bearer tokens, no roles (Phase 1 had no mutating route), no
cookies, no CORS and no TLS, and permits plain HTTP on a private address. Three new facts break that:

1. A browser cannot hold a bearer token safely (anything in web storage is readable by script), so the UI needs an
   `HttpOnly` cookie, and a cookie is attached by the browser to cross-site requests too (CSRF) and to requests that arrive
   through a DNS-rebound name.
2. The first mutating routes arrive in this epic, so "who may change things" must exist.
3. Passwords and session cookies would cross the LAN.

### Owner rulings reflected exactly

| ruling | where it lands |
|---|---|
| 2026-11-28: option 1 (server-side sessions); local users with Argon2id (RustCrypto `argon2`, parameters fixed in the ADR and measured on the host); roles `admin` and `viewer` on users and on tokens, existing tokens migrate to `viewer`; a single auth layer (SEC-10) accepting a cookie or a bearer token with the role per route from one route table; login throttling per username and per peer with a pure policy in core; the first admin created only by `wardenlens user add --role admin` on the host; no CORS; one crypto provider shared with the Tapo client of ADR 0012 (`ring` unless the spike finds a reason); certificate generation and a local CA are documented, not built | sections 1 to 7; section 8.4; Owner actions |
| 2026-11-29: "HTTP only with TLS, do not allow plain unprotected HTTP connections on anything that leaves localhost" | section 8.1: in-process rustls is **mandatory** on every non-loopback listener, `serve` refuses the bind at config load, plain HTTP is loopback only. This **replaces** the 2026-11-28 sentence "when TLS is off, the session cookie is only issued to loopback peers (so a plain-HTTP LAN login is refused)": with no plain non-loopback listener there is nothing to refuse, and section 4.4 keeps the check as a second line |
| 2026-11-29 clarification: the TLS requirement covers the HTTP listener (API, UI, HTTP live, WebSocket upgrades), not other protocols; WebRTC stays in scope (spike #341) and signals over this HTTPS/WSS listener | section 8.1 (scope), section 8.5 (ALPN) |
| cross-ADR ruling from the ADR 0010 security review and R6: `Secure` and HSTS keyed on the scheme of the browser-facing origin, never on loopback | section 8.7, with the truth table |
| R1, R2 | sections 4.2 and 4.3 |
| operating modes and Tailscale (epics #343, #371, owner-ruled): the mode is shown in unauthenticated health; `tailscale serve` is the default remote path with a loopback listener and an https browser origin | section 8.8 (ADR 0009 works in that setup), section 6.5 (health) |

## Options

### A. How the browser authenticates

1. **Server-side sessions** (chosen). A random 256-bit id in an `HttpOnly`, `Secure`-when-https, `SameSite=Strict` cookie; only
   its SHA-256 is stored; idle and absolute expiry; CSRF by SameSite plus the `Origin` rule plus a per-session CSRF header. Pros:
   revocable at once, no secret in script, one small table. Cons: a state table and a cache (section 7).
2. **Bearer token in memory or `sessionStorage` after a login exchange.** Rejected: any XSS reads it, a page reload loses it or
   forces web storage (#297 forbids both), and it cannot authenticate a `WebSocket` upgrade, which cannot carry headers.
3. **External identity provider or reverse-proxy authentication (OIDC, forward-auth).** Rejected: a household NVR would need a
   second service to be reachable at all, and trusting a forwarded identity header makes every proxy mistake an authentication
   bypass (ADR 0008 section 8 already treats forwarding headers as untrusted).
4. **Stateless signed cookie (JWT or similar).** Rejected: revocation (logout, `user disable`, a stolen cookie) needs state
   anyway, and a signing key becomes a second secret to protect and rotate.

### B. Password storage

| option | verdict |
|---|---|
| **Argon2id** (RustCrypto `argon2`) | chosen; owner ruled it; memory-hard; the PHC string carries its parameters so they can be raised later |
| scrypt, bcrypt, PBKDF2-HMAC-SHA256 | rejected: weaker per CPU-second against GPUs than a memory-hard function at the same latency (bcrypt 72-byte truncation, PBKDF2 not memory-hard) |
| Argon2id at the OWASP minimum (19 MiB, t=2, p=1) | rejected as the default: M1 shows this host verifies it in 33 ms, so a 64 MiB / t=3 setting (204 ms) costs an attacker six times more per guess and a legitimate login a fifth of a second |
| Argon2id at 128 MiB, t=3 | rejected: 413 ms and 256 MiB for two concurrent logins on a host that also holds the live hubs of ADR 0008 |

### C. Transport

1. **In-process rustls, mandatory off loopback** (chosen; the 2026-11-29 ruling). One certificate story for the UI, the API, HTTP
   live, `wss` and WebRTC signalling.
2. **Optional TLS** (the 2026-11-28 recommendation). Superseded by the ruling.
3. **Reverse proxy only.** Rejected as the only path: a proxy that buffers breaks streamed bodies (ADR 0008 risk 5) and the
   operator would have to run one before the NVR is usable. It stays supported: a TLS-terminating proxy on the same host in front of
   a **loopback** listener (`tailscale serve`, Caddy, nginx) is exactly the loopback case of section 8.8.
4. **mTLS.** Rejected: needs a client CA on every phone; the password and the session already authenticate the user.
5. **Crypto provider: `ring` or `aws-lc-rs`.** `ring` (chosen, the ruling's default; the spike found no reason to change it):
   `ring` 0.17.14 builds on this host with its C/asm step and is already what the ADR 0004 review preferred; `aws-lc-rs` needs a
   C and CMake toolchain in the builder image of ADR 0003. rustls' **default feature set is `aws_lc_rs`** (observed in the cached
   0.23.46 manifest), so the dependency **must** be declared with `default-features = false` and `ring`, or `aws-lc-rs` enters the
   tree silently.

## Decision

### 1. Principals and roles

- Two roles, `admin` and `viewer`, stored as small integer codes (`viewer` = 1, `admin` = 2, `CHECK (role IN (1, 2))`, an
  unknown code is a typed error, never a default). `admin` can do everything `viewer` can.
- A **principal** is `Session { user_id, role, session_id_digest }` or `Token { token_id, role }`. The **principal key**, used by
  the per-principal caps of ADR 0007 section 9 and ADR 0008 section 7, is the token id for a token and the user id for a session
  (the definition of those ADRs, unchanged).
- Tokens gain a role. The token codec of ADR 0004 (`wl_<id>_<secret>`, SHA-256 of the secret) is **unchanged**; the role is a
  column, not part of the token. Existing rows migrate to `viewer`. `wardenlens token create` gains `--role admin|viewer`,
  default `viewer`. There is still **no API to mint tokens** (a stolen token must not mint more); the first mutating routes
  of this epic use sessions or an explicitly created `admin` token.
- A user has one role. Role changes and disabling happen only through the CLI (section 2.6) and reach a running server through
  the cache (section 7) within its bound.
- `viewer` reads cameras, recordings, storage, events and live video, and reads and writes **its own** preferences. `admin`
  additionally changes cameras and vendor accounts. The exact set is the route table (section 6.2).

### 2. Users and passwords

1. **Storage.** The password hash lives in the **index** (a PHC string), not in the vault: it is not reversible and is not a
   secret the service must replay, which is what the vault of ADR 0006 is for. A copy of the index does not yield passwords, only
   a 64 MiB-per-guess cracking job. (The Tapo cloud password of ADR 0012 is a replayed secret and goes to the vault.)
2. **Username** (core, `Username::parse`): 1 to 32 bytes of `[a-z0-9._-]`, first character `[a-z0-9]`. Uppercase is **refused at
   creation** (never silently lowered); the login route lowercases (ASCII) the submitted name before parsing and treats a name
   that does not parse as an unknown user (it still pays the dummy verification, section 2.5). At most **64 users**.
3. **Password rules** (checked at `user add` and `user passwd`, not at login): 12 to 256 bytes of UTF-8, no NUL, not equal to the
   username. There are no composition rules. A common-password list is **not built** (open risk 6).
4. **Argon2id parameters, fixed:** `m = 65536` KiB (64 MiB), `t = 3`, `p = 1`, version `0x13`, 32-byte output, 16-byte random
   salt (`getrandom`). Stored as the PHC string `$argon2id$v=19$m=65536,t=3,p=1$<salt>$<hash>` (at most 256 bytes, a `CHECK`).
   Measured in M1: **204 ms median** on this host (OpenSSL's C Argon2id; the Rust crate was not available offline, so the
   implementing task #292 must record its own median of at least 10 runs; the accepted band is **100 to 600 ms** and a result
   outside it is reported back to this ADR, not tuned silently). `p = 1` on purpose: one core per verification, so two concurrent
   logins use two of the host's four cores.
   - **Verification bounds on the stored string** (a tampered index must not become a CPU or memory bomb): only `argon2id`
     `v=19`; `m <= 262144` KiB, `t <= 10`, `p <= 4`; anything else is a typed error and the user cannot log in.
   - **Rehash on login:** a successful login whose stored parameters differ from the current constants rewrites the hash
     (best effort; failure is logged and ignored).
   - **Concurrency:** verifications run on the blocking pool behind a `Semaphore` of **2 permits** (at most 128 MiB at once); a
     request that cannot get a permit within **2 s** answers `503 unavailable` with `Retry-After: 5`. The throttle (section 5) is
     checked **before** the permit, so a flood of failures is stopped by the throttle, not by this queue.
   - The password is held in a `SecretString` (secrecy 0.10.3, already in the workspace) and the Argon2 memory is zeroised (the
     `argon2` crate's `zeroize` feature); neither appears in `Debug` or trace output (SEC-6).
5. **Equal-cost failures.** An unknown user, a name that does not parse, a disabled user, a wrong password and a password over
   256 bytes all return the same `401` and **each runs exactly one Argon2id verification** (against a dummy hash made at start-up
   with the current parameters). The test counts verifications through a seam; it does not time them.
6. **User management is CLI-only, on the host:** `wardenlens user add <name> --role admin|viewer`, `user list`, `user passwd
   <name>`, `user disable <name>`, `user role <name> admin|viewer` (task #294). Passwords come from a TTY prompt or stdin, never
   argv. **The first admin exists only because someone ran `user add --role admin` on the host**; there is no setup page, no
   default account and no API that creates a user. `passwd` and `disable` delete the user's sessions in the same transaction.
7. **Index shape** (migration number assigned at implementation, after ADR 0007's; ADR 0005 section 5 scheme, `STRICT`):

   ```sql
   users(id INTEGER PRIMARY KEY AUTOINCREMENT,             -- never reused
         name TEXT NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 32),
         role INTEGER NOT NULL CHECK (role IN (1, 2)),
         password_hash TEXT NOT NULL CHECK (length(password_hash) BETWEEN 1 AND 256),
         disabled INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1)),
         created_at_ms INTEGER NOT NULL, password_changed_at_ms INTEGER NOT NULL,
         preferences TEXT NOT NULL DEFAULT '{}' CHECK (length(preferences) <= 2048))
   sessions(digest BLOB PRIMARY KEY CHECK (length(digest) = 32),   -- sha256 of the session id
            csrf_digest BLOB NOT NULL CHECK (length(csrf_digest) = 32),
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            created_at_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL)
   -- index on sessions(user_id); ALTER TABLE api_tokens ADD COLUMN role INTEGER NOT NULL DEFAULT 1 CHECK (role IN (1, 2))
   ```

   No column holds a plaintext session id, CSRF token or password (a schema assertion tests it). The index crate stays plain
   data access; it never hashes or compares a secret (ADR 0004).

### 3. Sessions

1. **Id.** 32 bytes from `getrandom`, unpadded base64url, exactly 43 characters. The store keeps `sha256(id bytes)` only (256
   bits of entropy, so a fast hash suffices, as for tokens). Constant-time compare (`subtle`).
2. **CSRF token.** A second independent 32-byte random value, 43 characters, minted at login, returned in the login and
   bootstrap bodies and never in a cookie; only its SHA-256 is stored; fixed for the life of the session.
3. **Cookie** (exact; the name depends on R6 and the environment, section 8.7):
   - secure origin: `Set-Cookie: __Host-wl_session=<id>; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=<seconds to absolute expiry>`
   - not secure (plain loopback only): `Set-Cookie: wl_session=<id>; Path=/; HttpOnly; SameSite=Strict; Max-Age=<same>`
   - when `service.environment` is `staging` the name is `__Host-wl_staging_session` / `wl_staging_session`: **cookies are
     scoped by host, not port**, so a production and a staging listener on the same host name would otherwise overwrite each other's
     session (ADR 0013, task #329).
   - No `Domain` attribute (the `__Host-` prefix forbids it and it keeps the cookie host-only), no `Expires`, no other cookie.
   - **Reading:** the request must carry **exactly one** cookie with that name, the whole `Cookie` header is at most 4096 bytes
     and at most 64 pairs; a duplicate name (cookie tossing) or an oversized header is "no credential" (`401`). The value must be
     43 characters of the base64url alphabet before any lookup.
4. **Expiry** (both checked at every request and by the cache): **idle 12 h** (`auth.session_idle_secs` = 43200, range 600 to
   604800) and **absolute 7 days** (`auth.session_absolute_secs` = 604800, range 3600 to 2592000; idle must not exceed absolute,
   refused at config load). Whichever comes first ends the session, at the exact millisecond (`now >= limit` is expired).
   `last_seen` is advanced by authenticated REST requests (not by the 30 s re-validations of long-lived responses, which are
   read-only per ADR 0007 section 9 and ADR 0008 section 6) and **persisted at most once per 60 s per session**, off the request
   path; a lost write only makes expiry earlier, never later. The UI's periodic REST calls keep a wall display alive; an open
   socket alone does not.
5. **Fixation and rotation.** Login always mints a fresh id and CSRF token; a session cookie sent with the login request is
   revoked. **At most 8 sessions per user** (the oldest is deleted when a ninth is created) and 512 in total.
6. **End of a session:** `DELETE /api/v1/session` (logout; deletes the row, answers `204` and the same cookie with `Max-Age=0`);
   `user passwd` / `user disable`; expiry; a user deleted. An expired or revoked session presented on a request gets `401` **and**
   the clearing `Set-Cookie`. Expired rows are pruned by an explicit `prune_expired(now)` call on a 1 h timer and at login.
7. **Cache-Control and logging.** Every `/api/` response is `no-store` (ADR 0010). `Cookie`, `Set-Cookie` and the CSRF header are
   marked sensitive outside `TraceLayer`, like `Authorization` (ADR 0004 section 9, #118): the existing layer only names
   `Authorization`, so #293 must extend it and test that none of them appears in trace output.

### 4. CSRF, Origin and transport checks (R1, R2)

A bearer-token caller is not a browser with ambient credentials. Everything in this section applies to **cookie
authentication**, except where it says a bearer client's `Origin` is checked **when present**.

**4.1 Which credential.** If an `Authorization` header is present it is the only credential considered (a malformed one is
`401`; there is no fallback to the cookie), so a request can never be authenticated by one credential and checked as the other.

**4.2 The `Origin` rule (R1, owned here).**

- **The allowed set** is built once at start-up from the configuration: for every **TLS listener** the derived
  `scheme://host[:port]` of `api.listen` (the address literal; a wildcard address derives nothing), for a **loopback** listener
  the three loopback origins `http(s)://127.0.0.1:<port>`, `[::1]:<port>` and `localhost:<port>` (scheme by whether that
  listener has TLS), plus every entry of **`api.allowed_origins`** (section 8.2). The latter is how a loopback TLS-terminating
  proxy is named, for example `https://nvr.example`.
- **The comparison** is on `(scheme, ASCII-lowercased host, effective port)` where the effective port is the default (80 or 443)
  when absent; an IPv6 host is compared in its canonical form. It is **never** made against the request `Host` header alone,
  because a DNS-rebound request carries the attacker's name in `Host` and the victim's cookie.
- `Origin` **must be in the set when present** (any method, any credential). `null`, a value that does not parse as
  `scheme://host[:port]` with nothing else, or more than one `Origin` header is `403 origin_not_allowed`.
- **A cookie-authenticated unsafe method (`POST`, `PUT`, `PATCH`, `DELETE`) and a cookie-authenticated WebSocket upgrade
  REQUIRE `Origin`**; its absence is `403 origin_not_allowed`. A bearer-token client may omit it. The login `POST /api/v1/session`
  (unauthenticated, so the cookie rule above does not apply) also requires `Origin`: it is the login-CSRF defence.
- **`Sec-Fetch-Site`**, when present on a cookie-authenticated request, must be `same-origin` or `none`; `same-site` (another
  port of the same host) and `cross-site` are `403 csrf_failed` (ADR 0008 section 6 rule 3). It is never relied on alone.
- Unit tests are table-driven over scheme x host case x default-port spelling x `null` x duplicate header x IPv6 x trailing
  garbage; expected values are written literally in the table (TEST-8).

**4.3 The CSRF header (R2, owned here).**

- Name **`X-Wardenlens-Csrf`**; value the 43-character CSRF token of the session, compared in constant time against the stored
  digest.
- **The UI client attaches it to every request it makes, GET and HEAD included.** **The server requires it** on unsafe methods
  and on the cookie-authenticated **media GETs** of ADR 0008 section 6 rule 1 (`live`, `clip`, `recap`, `recordings/{id}/file`,
  `live/capabilities`): missing or wrong is `403 csrf_failed`. Other cookie GETs do not require it. Because a cross-site page
  cannot set a custom header without a CORS preflight (the API never grants one: **no CORS headers are ever emitted**) and cannot
  read the bootstrap body, the header proves a script on our origin made the request. #297 tests the client attaching it
  everywhere and the server requiring it on exactly that set; the route table of section 6.2 carries a `csrf` column that
  drives it, so the set has one source.
- The UI never uses `<video src>` or `<img src>` with a cookie (it uses `fetch` into MSE or a `Blob`) and its CSP `media-src`
  is `blob:` only (ADR 0010).
- `GET /api/v1/session` (the bootstrap that hands out the token) and the login `POST` do not require it; they are protected by
  `SameSite=Strict`, the `Origin` rule, and the fact that no cross-origin script can read the response.

**4.4 Cookies are issued only where it is safe.** Login (the only place a cookie is minted) is refused with `403
insecure_transport` unless the connection is TLS **or** the TCP peer is loopback (the loopback listener and `tailscale serve`
cases). Config load already forbids a plain non-loopback listener (section 8.1), so this is the second line: it makes a wiring
bug (a plain listener on a LAN address) fail closed instead of issuing a cookie in clear.

### 5. Login throttle (pure policy in core, `now` is an input)

Failures only are counted, in memory, in a sliding window of **15 minutes**. Throttled attempts are **not** counted and do **not**
run a hash. A request over a limit gets `429 too_many_attempts` with `Retry-After` = seconds until the oldest counted failure of the
offending scope leaves its window (minimum 1, maximum 900).

| scope | failures allowed per 15 min | key |
|---|---|---|
| username | **5** | the lowercased submitted name, truncated to 64 bytes, **whether or not the user exists** (so a `429` is not an existence oracle) |
| peer address | **20** | the client address as resolved by the forwarding rules of ADR 0008 section 8 (the TCP peer unless it is in `api.trusted_proxies`); an IPv6 address is keyed on its /64 |
| all logins | **60** | one global bucket (backstop against a distributed guess) |

- A **successful** login clears the username bucket (not the peer or global one).
- Memory is bounded: at most 4096 username keys and 4096 peer keys, each holding at most its limit of timestamps; when full the
  **oldest key is evicted**, which an attacker can use to reset a username bucket but then still meets the peer and global
  buckets.
- The state is not persisted: a restart clears it (accepted; the attacker needs a restart of the service).
- Policy tests: a proptest that no interleaving of users and peers lets more attempts through than the table in any 15-minute
  window (#290), and a boundary test at the exact millisecond a failure ages out.
- The log line for a failure carries the peer and the **first 8 hex digits of `sha256(lowercased name)`**, never the name or
  the password (a user may type a password into the name field); sampled one in 64 as the token failures are.

### 6. One authentication layer and one route table (SEC-10)

**6.1 Order of checks** for every request (a refusal never holds a permit and never reaches the handler):

1. header shape: `Authorization` at most 128 bytes, `Cookie` at most 4096 (section 3.3);
2. **authenticate** from the in-memory snapshot (section 7): a bearer token (ADR 0004 verification, with the dummy-digest path) or
   the session cookie; `401 unauthorized` on none, bad, expired, revoked or disabled;
3. **role** from the route table (section 6.2): `403 forbidden` when the role is too low, when the (method, route) is not in the
   table, or when a session-only route is reached with a bearer token (fail closed, never "viewer by default");
4. the **transport class** of ADR 0008 section 8, on the routes whose table row says so (HTTP live): `403 transport_not_allowed`;
5. for a cookie: `Sec-Fetch-Site`, `Origin`, then the CSRF header (section 4); for a bearer: `Origin` when present;
6. the handler, which takes the per-principal and global caps last (ADR 0007 section 9, ADR 0008 sections 6 and 7).

This is ADR 0008 section 6 rule 4 with the role check added after authentication. A path that matches no route is
authenticated first and then `404` (ADR 0004 and ADR 0010 section 5: unknown `/api/` path is `401` without a credential and
`404` with one); non-`/api/` paths are the UI's public assets (ADR 0010).

**6.2 The route table** is one `const` slice in `wardenlens-api` and the only place a route's access is stated. One row:
`{ method, path pattern (the axum matched path), access, csrf, transport_class }`.

| `access` | meaning |
|---|---|
| `Public` | no credential (health, login) |
| `Viewer` | any authenticated principal, session or token (admin included) |
| `Admin` | role `admin`, session or token |
| `SessionViewer` | a session of any role; a bearer token gets `403` (own preferences, own logout) |

`csrf` is `Always` (unsafe methods and the ADR 0008 media GETs) or `Never`. Initial content:

| route | access | csrf | note |
|---|---|---|---|
| `GET /api/v1/health` | Public | Never | the body is ADR 0004's, ADR 0010's `ui` and ADR 0014's `mode` (section 6.5) |
| `POST /api/v1/session` | Public | Never | login: Origin required, throttled, `Content-Type: application/json`, body at most 4 KiB |
| `GET /api/v1/session` | SessionViewer | Never | bootstrap (section 6.4) |
| `DELETE /api/v1/session` | SessionViewer | Always | logout |
| `GET`/`PUT /api/v1/me/preferences` | SessionViewer | GET never, PUT always | |
| `GET /api/v1/openapi.json`, `/cameras`, `/recordings`, `/storage`, `/events`, `/events/ws` | Viewer | Never | `events/ws`: cookie upgrades need `Origin` |
| `GET /api/v1/recordings/{id}/file`, the `live` routes, `live/capabilities`, `clip`, `recap`, `live/ws` | Viewer | Always (HTTP) / Origin (`live/ws`) | ADR 0008 sections 6 and 8; `live` HTTP rows set `transport_class` |
| camera-change and vendor-account routes (ADR 0012) | Admin | Always | owned by ADR 0012's tasks; they add rows, never bypass the table |

Tests (#293): a loop over **every route of the router** (the OpenAPI paths plus the non-documented upgrade routes) asserts it has
a row and every row has a route; unauthenticated is `401` except `Public`; a viewer is `403` on `Admin`; an admin passes. A route
without a row fails the test and answers `403` at run time. **Mutation checks** recorded in the PR (TEST-8): removing the role
lookup, the `Origin` check, the CSRF compare or the cookie-or-bearer exclusivity each fails a named test.

**6.3 Errors.** All bodies are `{"error":"<code>"}` and nothing else (the existing coarse mapping gains distinct codes):

| status | code | when | extra |
|---|---|---|---|
| 400 | `bad_request` | malformed body, wrong `Content-Type` shape | |
| 401 | `unauthorized` | no, bad, expired, revoked or disabled credential; every login failure | `WWW-Authenticate: Bearer`; an invalid session also clears the cookie |
| 403 | `forbidden` | role too low; route not in the table; session-only route with a token | |
| 403 | `origin_not_allowed` | `Origin` not in the set, `null`, malformed, duplicated, or required and absent | |
| 403 | `csrf_failed` | CSRF header missing or wrong; `Sec-Fetch-Site` `same-site` or `cross-site` | |
| 403 | `insecure_transport` | login on a plain connection from a non-loopback peer | |
| 413 | `payload_too_large` | login body over 4 KiB | |
| 415 | `unsupported_media_type` | login without `Content-Type: application/json` | |
| 429 | `too_many_attempts` | throttle (section 5) | `Retry-After` |
| 503 | `unavailable` | a store call or the auth step exceeded its timeout; the snapshot is older than 300 s; no hash permit within 2 s | `Retry-After: 5` |

**6.4 Session bootstrap.** `POST /api/v1/session` (login, `200` plus the cookie) and `GET /api/v1/session` return the same body:

```json
{"user":{"name":"alice","role":"admin"},
 "csrf_token":"<43 characters>",
 "environment":"production",
 "ui_bundle":"0123456789abcdef",
 "idle_expires_at_ms":1764453200000,
 "absolute_expires_at_ms":1764996400000}
```

`environment` is `service.environment` (`production` or `staging`, task #287) and drives the badge; `ui_bundle` is the 16-hex
bundle id of ADR 0010 section 9 (`null` when no UI bundle is loaded), which is the **session field ADR 0010 asked this ADR to
add**; the client reloads once on a mismatch, as ADR 0010 specifies. The key `mode` is **reserved** for ADR 0014 should it want
the operating mode in the bootstrap as well as in health. Unknown keys are ignored by clients. An unauthenticated `GET` is the
bare `401`, which sends the UI to its login page (the login response carries `ui_bundle` too).

**6.5 Health.** `GET /api/v1/health` stays `Public`, returns **no user, session, role or origin data**, and carries the fields
ADR 0004 (`status`), ADR 0010 (`ui`) and ADR 0014 (`mode`, the owner-ruled operating mode) define. This ADR decides none of
them.

### 7. The in-memory principal and revocation cache (ADR 0007 risk 12, #390)

**Problem.** Authentication reads the `Mutex<Index>` that the event writer, the recorders and the storage task share, so a stalled
index stalls authentication, new connections and the 30 s re-validations. The CLI (`token revoke`, `user disable`, `user passwd`)
runs in **another process** and writes the same file, so an in-process notification cannot carry a revocation to the server.

**Design.** An immutable `AuthSnapshot` (all tokens, all users, all live sessions; at most 10,000 + 64 + 512 small rows) held
behind `RwLock<Arc<AuthSnapshot>>` (the lock is held only to clone the `Arc`). **A request never touches the index**: the verdict
is a pure function of the snapshot, the request and `now` (core; the lookup logic, the expiry rule and the principal key are
pure). Unknown ids in a fresh snapshot are `401` without a store call.

- **Refresh path, independent of the event writer.** A refresher task loads the snapshot through a **read-only reader** (WAL
  readers do not wait for the writer): it polls `PRAGMA data_version` every **1 s**, reloads when it changed, and reloads anyway
  every 30 s. The reader is a second read-only handle of the index crate (task #291 adds it; **ADR 0005 section 5's same-process
  registry must allow it**, an amendment that task records). **Fallback if that is refused:** the same refresher goes through the
  shared lock, off the request path. The benefit then is smaller but real: requests still never wait on the lock, and a stalled
  index only ages the snapshot (below).
- **Invalidation rules.**
  1. A change made by the **CLI** (`token revoke`, `user disable`, `user passwd`, `user role`, `token create`, `user add`) becomes
     visible within the poll interval plus one reload, **normally under 2 s**. A newly created token or user can therefore
     answer `401` for up to that long (documented in `docs/deploy.md`).
  2. A change made **by the API itself** (login adds a session, logout removes one) is written to the index with a **2 s timeout**
     and then applied to the snapshot at once (write-through), so the acting client sees it immediately; a timeout answers `503`.
  3. Expiry is evaluated at request time from the stored millisecond timestamps, never from a timer.
  4. **Staleness.** A snapshot not refreshed for **60 s** is *stale*: requests are still answered from it (a store outage must not
     log everybody out), the age is exported in the health error list of ADR 0007's pattern and logged; at **300 s** it is *too
     stale* and every authenticated request answers `503 unavailable` (never `401`, so the UI shows "server busy", not a login
     prompt). A stale snapshot never resurrects an entry a later load removed.
  5. The ADR 0007 section 9 / ADR 0008 section 6 **30 s re-validation** reads the snapshot: *definite negative* (token revoked,
     session ended or expired, user disabled) closes with 4401; a too-stale snapshot or a failed read is an *error*, not a
     negative, and counts toward the 3 failed periods (1011).
- **Timeouts.** Every await on the store in an authentication path (login insert, logout delete, `last_seen` write, rehash) has a
  **2 s timeout** and answers `503 unavailable` with `Retry-After: 5`. The whole authentication step of a **WebSocket upgrade**
  has a **2 s deadline** as well, so a wedged cache or lock answers `503` before the upgrade, never a hung connection, and holds
  no permit (the order of ADR 0007 section 9).
- **Tests (#293, #291):** a revocation through a second handle is `401` within 2 s of virtual time; with the index lock held by
  the test, requests are still answered from the snapshot; a snapshot made too stale answers `503`; a store call over its timeout
  answers `503`; a removed entry stays removed after a stale snapshot is swapped back in.

### 8. TLS

**8.1 Mandatory off loopback.** The listener is classified by `api.listen`: **loopback** is `127.0.0.0/8`, `::1` and the
IPv4-mapped forms of loopback; **everything else** (RFC 1918, unique-local, link-local, CGNAT with its opt-in, and every wildcard
including `0.0.0.0`, `::` and `::ffff:0.0.0.0`) is non-loopback. **Config load refuses a non-loopback `api.listen` unless both
`api.tls_cert_file` and `api.tls_key_file` are set**, with a typed error that names the keys and the observed cause ("`api.listen`
is not loopback and `api.tls_cert_file` / `api.tls_key_file` are not both set"), and no address (ERR-5, ERR-6). The existing bind
classes, `allow_unspecified_bind` and `allow_cgnat_bind` of ADR 0004 section 9 are unchanged and **layered under** this rule (a
bind must pass both); ADR 0015 (#375) adds the mode ceiling on top. Plain HTTP is served on a loopback listener only. The rule
covers the HTTP listener only (API, UI, HTTP live, `wss`, WebRTC signalling); camera protocols are not served by it.

**8.2 Config keys** (`[api]`, task #287; absolute paths with the path rules of the other keys; all validation is pure, files are
opened by the shell through `wardenlens-fsutil`, SEC-4):

| key | default | rule |
|---|---|---|
| `api.tls_cert_file` | unset | absolute path of a PEM certificate chain; set together with the key or not at all |
| `api.tls_key_file` | unset | absolute path of a PEM private key |
| `api.allowed_origins` | `[]` | at most 16 entries, each at most 255 bytes, `scheme://host[:port]` with nothing else (no path, query, userinfo, wildcard, trailing slash); scheme `https`, or `http` **only for a loopback host** (`localhost`, `127.0.0.1`, `[::1]`); duplicates after normalisation refused |
| `api.hsts_max_age_secs` | 31536000 | 0 to 63072000; 0 sends `max-age=0` (the way to clear a browser's pin) |
| `auth.session_idle_secs`, `auth.session_absolute_secs` | 43200, 604800 | section 3.4 |

Further load-time refusals, each a typed variant with one test: a TLS listener on a **wildcard** address with an empty
`api.allowed_origins` (no origin could ever be derived, so no login could succeed); `idle > absolute`. There is no key to
turn off TLS on a non-loopback bind, to force `Secure`, or to disable the `Origin` check.

**8.3 Certificate and key loading.** Read through `wardenlens-fsutil` (no symlinks, regular file, owned by the service user). The
**key file** follows the vault key-file rule of ADR 0006 (refuse group or world access, `mode & 0o077 != 0`, including the
Docker-secret mode question that ADR 0006 leaves to #69); the certificate may be world-readable. Size caps (SEC-2): certificate
chain file at most 64 KiB and 4 certificates, key file at most 16 KiB and exactly one key. PEM is parsed with `rustls-pki-types`
(its built-in `PemObject`, observed in 1.15.1), so **`rustls-pemfile` is not needed**. Accepted keys are what the `ring`
provider's `load_private_key` loads (PKCS#8, SEC1 `EC PRIVATE KEY`, PKCS#1; ECDSA P-256 and P-384 and RSA; an encrypted key is a
typed error). `CertifiedKey::keys_match` must succeed (observed in M2: a mismatched key is detected). Errors name the file's
**path** and the rule that failed, never its content.

**8.4 Certificate bootstrap for a LAN: documented, not built** (the 2026-11-28 ruling, kept). The recipe is the one verified in
M2: a **local CA** (ECDSA P-256, `CA:TRUE,pathlen:0`, `keyCertSign`) and a **leaf** from it (ECDSA P-256, `CA:FALSE`,
`digitalSignature`, EKU `serverAuth`, a SAN for **every** name and address a browser will type, 397 days), installed on each
client as a trusted root. A bare self-signed leaf is **not** recommended: M2 shows rustls-based clients reject a leaf used as its
own trust anchor (`UnknownIssuer`), and browsers need a manual exception per device that trains people to click through. The
CA key stays off the NVR host. The commands are in Appendix A and go to `docs/deploy.md` (task #329). A `wardenlens tls init`
subcommand needs `rcgen` and is an optional follow-up (Owner actions); the Tailscale path (`tailscale serve`, or `tailscale cert`
files with #387) needs no CA at all.

**8.5 Protocol.** **TLS 1.3 only** on the server (`with_protocol_versions(&[&TLS13])`; M2: a TLS 1.2-only client is refused with
`Tls12NotOfferedOrEnabled`); no client certificates; no 0-RTT. Any browser of the last several years speaks 1.3. **ALPN offers
`h2` then `http/1.1`** (M2: an `h2`+`http/1.1` client negotiates `h2`, an `http/1.1`-only client gets `http/1.1`), because ADR 0008
relies on HTTP/2 for LAN live streaming. A browser `WebSocket` offers `http/1.1` only, so the upgrade is HTTP/1.1 on the TLS
listener and there is no RFC 8441 (ADR 0007 section 9, ADR 0008). **This amends ADR 0004 section 9 and tasks #295/#358:** the
accept loop is no longer `http1_only` on the TLS listener; a loopback plain listener keeps HTTP/1.1 only (no h2c, no prior
knowledge). A TLS handshake must complete within the `header_read_timeout` of 10 s while holding its connection permit; the
connection-level bounds for h1 and h2 (write stall, h2 idle, R9 abort) are #344's (cross-ADR rulings R3 and R9).

**8.6 Reload.** The certificate and key are re-read, validated and swapped into a `ResolvesServerCert` holding an
`Arc<CertifiedKey>`:

- on **`SIGHUP`** (tokio's safe unix signal API), and
- when a **fingerprint of either file** (`dev`, `ino`, `size`, `mtime_ns`, `ctime_ns`) differs from the loaded one, polled every
  **60 s** (so `tailscale cert` or a renewal cron needs no hook; the timestamp granularity residual is that two writes inside one
  clock tick with an equal size go unnoticed until `SIGHUP`).

A failed reload (unreadable, invalid, key mismatch, only one of the pair replaced so far) **keeps the old certificate**, is logged
once per failing fingerprint at `warn` with the typed cause, and is retried every poll until it succeeds or the files match what is
loaded. New handshakes use the new certificate, open connections keep theirs, nothing restarts. **Start-up** with an unusable
pair refuses to serve (exit non-zero, typed error). Expiry is **not parsed** in v1 (no X.509 parser enters the tree): an expired
certificate is served and the browser refuses it; the operator watches the date. Open risk 3.

**8.7 `Secure` and HSTS (R6), one definition.** `secure_origin = (the listener has TLS) OR (api.allowed_origins contains an
https entry)`. Computed once from the config, never from the peer address and never from loopback-ness.

| listener | `api.allowed_origins` has https | `secure_origin` | cookie | HSTS |
|---|---|---|---|---|
| non-loopback, TLS (mandatory) | any | yes | `__Host-wl_session`, `Secure` | sent |
| loopback, TLS | any | yes | as above | sent |
| loopback, plain, **behind `tailscale serve` or another TLS proxy** | yes | **yes** | as above | sent |
| loopback, plain, direct browser at `http://localhost` | no | no | `wl_session`, no `Secure` | not sent |
| non-loopback, plain | n/a | refused at config load (section 8.1) | | |

The second-to-last row is why the rule is not keyed on loopback: behind `tailscale serve` the listener is loopback and the
browser's origin is https. `Strict-Transport-Security: max-age=<api.hsts_max_age_secs>` (default `max-age=31536000`, **no
`includeSubDomains`, no `preload`**: the NVR must not pin its operator's other subdomains) is added to **every** response of the
router when `secure_origin`; a browser ignores it on a plain response and honours it when the proxy delivers it over https. HSTS
is ignored for IP-literal hosts. Consequence to accept: with a local-CA certificate, a browser that lacks the CA hard-fails
instead of offering a click-through (intended, and the reason the recipe installs the CA). A mixed setup (loopback plain **and** an
https origin, browser at `http://localhost`) gets the Secure cookie, which Safari does not accept over `http://localhost`; use the
https origin.

**8.8 Loopback and Tailscale deployments.**

- **Existing loopback-only deployments keep working unchanged:** `api.listen = "127.0.0.1:<port>"`, plain HTTP, no TLS keys,
  bearer tokens as today, the cookie without `Secure` for a browser on the same host.
- **`tailscale serve` (the default remote path, ADR 0015 / #371):** `tailscaled` terminates TLS and forwards to a **loopback**
  listener; configure `api.listen = "127.0.0.1:<port>"` and `api.allowed_origins = ["https://nvr.example"]` (the node's https
  name). Row 3 of the table in section 8.7 applies: Secure `__Host-` cookie, HSTS, `Origin` is the https name. How the peer is classed
  (`api.trusted_proxies`, the tailnet prefixes) is **ADR 0015's** (ADR 0008 section 8 gives the mechanism); this ADR uses
  whatever address that classifier resolves as the peer key of section 5. Test #383 covers the fake TLS proxy end to end.
- **Docker.** The container listens on `0.0.0.0` on a bridge network, which is non-loopback, so the sample config
  `docs/config.docker.toml` **no longer starts** without TLS. There is deliberately **no key** that lets a "published to host
  loopback only" container serve plain HTTP: the process cannot verify the publish, and the owner ruled out plain HTTP off
  localhost. The migration is either (a) mount the certificate and key as compose secrets and set `api.tls_cert_file`,
  `api.tls_key_file` and `api.allowed_origins` (the LAN path), or (b) `network_mode: host` with `api.listen = "127.0.0.1:<port>"` behind
  `tailscale serve` (the remote path). **The live deployment of #70 must be migrated by the owner before any build with this rule
  is deployed to it** (Owner actions); #287/#295 must not be deployed there meanwhile.
- **The container health probe** (`wardenlens health`, ADR 0004 section 9) reads the config and, when the listener has TLS,
  speaks TLS to its own loopback address **without verifying the chain** (it sends no credential, reads a status line and
  nothing else, over loopback; M2 shows a leaf cannot be pinned as a trust anchor). The alternative, a second plain loopback
  listener that serves only health, was rejected as extra attack surface.

### 9. What is logged and never logged

Logged: login success and failure (peer, name digest, outcome), logout, user create/disable/passwd/role (by the CLI), TLS reload
success and failure with the typed cause, snapshot staleness. **Never** logged or put in an error: a password, a session id, a CSRF
token, a hash string, a private key or its path's content, a cookie or `Set-Cookie` value, a bearer token (SEC-6).

## Measurements

Host: Intel Core i5-4690K, 4 cores, 23 GiB, the production NVR running (load average 1.0 to 1.5); synthetic inputs only; all
scratch code lived in `mktemp` directories under the session scratchpad and was removed afterwards. The sources are inlined in
Appendix A and B.

**M1. Argon2id cost** (`python3 -I bench.py`, Python 3.14, `cryptography` 46.0.5 which calls OpenSSL 3.5.5's Argon2id; fixed
synthetic 16-byte salt and password; 15 runs per row):

| m (MiB) | t | p | median | min | max |
|---|---|---|---|---|---|
| 19 | 2 | 1 | 33 ms | 31 | 48 |
| 45 | 1 | 1 | 65 ms | 64 | 67 |
| 64 | 2 | 1 | 149 ms | 147 | 153 |
| **64** | **3** | **1** | **204 ms** | 200 | 208 |
| 64 | 3 | 4 | 129 ms | 123 | 136 |
| 128 | 3 | 1 | 413 ms | 409 | 425 |

Reading: the chosen row costs 204 ms of one core. **Limit of the measurement:** this is a C implementation, not the RustCrypto
`argon2` crate (`cargo info argon2 --offline` and the cache do not hold it), which has no SIMD and is typically slower; the
implementing task measures the real crate and the band in section 2.4 decides.

**M2. Certificate recipe and rustls behaviour** (`openssl` 3.5.5; `rustls` 0.23.46 with `default-features = false`, features
`ring`, `std`, `tls12`, built `--offline` from the cache; in-memory client and server connections, no sockets):

| case | result |
|---|---|
| leaf from the local CA, `keys_match` | `Ok` |
| certificate with another key | mismatch detected |
| client trusts the CA, offers `h2` and `http/1.1` | TLS 1.3, ALPN `h2` |
| client trusts the CA, offers `http/1.1` only | TLS 1.3, ALPN `http/1.1` |
| name not in the SAN (`other.example`) | refused: certificate not valid for name |
| IP in the SAN | accepted |
| the leaf itself used as the trust anchor | refused: `UnknownIssuer` |
| TLS 1.2-only client against the 1.3-only server | refused: `Tls12NotOfferedOrEnabled` |

`cargo deny` 0.22.0 with this repository's `deny.toml` over that dependency graph (`rustls`, `ring`, `rustls-webpki`,
`rustls-pki-types`, `untrusted`, `subtle`, `zeroize`, `once_cell`, `cc`): **`bans ok, licenses ok, sources ok`** (advisories not
checked offline; the implementing task runs the full gate). `ring` builds here, so the builder image needs a C compiler, which
ADR 0003's image already has (not re-verified for the Docker builder stage; #295 checks it).

## Consequences

- Easier: one auth layer, one route table and one error vocabulary; revocation and role changes with a stated latency; a stalled
  index no longer stops authentication; the UI gets one bootstrap call; TLS has one rule (mandatory off loopback) and one
  definition of `Secure`/HSTS that holds behind `tailscale serve`.
- Harder or accepted:
  - **The Docker deployment and any LAN deployment must configure TLS** before they start; `docs/deploy.md` and the compose
    files change (#329, #287, #295), and the live deployment needs the owner's migration first.
  - A local CA must be installed on each client device; an HSTS-pinned host with a missing CA hard-fails.
  - 64 MiB per login verification, at most two at a time.
  - A token or user created by the CLI is usable only after up to about 2 s.
  - The login throttle lets an attacker on the LAN lock a **username** for 15 minutes (5 failures); the owner can still use a
    token or restart the service; this is the usual trade and is accepted.
  - HTTP/2 on the TLS listener enlarges the accept loop's attack surface (R3, R9 and #344 cover the bounds).
  - Tokens still never expire (ADR 0004); a session does.
- To do: the tasks of the table below; ADR 0004's back-reference; `docs/deploy.md` recipe and migration steps.

## Open risks and follow-ups

1. **The Rust Argon2id crate was not measured** (M1 is OpenSSL's C code). #292 measures it; outside 100 to 600 ms is reported to
   this ADR.
2. **Index reader.** The cache's reader needs a second read-only handle that ADR 0005's same-process registry currently refuses
   (`AlreadyOpenInProcess`); #291 amends ADR 0005 or the fallback of section 7 ships, which still fixes the request path.
3. **Certificate expiry is not parsed** (no X.509 parser in the tree). A follow-up may add a parser or `rcgen`-side check and a
   warning at 21 days; until then expiry is the operator's calendar.
4. **The health probe does not verify the chain** over loopback. Acceptable because it sends nothing secret; revisited if the
   probe ever sends a credential.
5. **Login throttling is in memory and per process**; a restart clears it, and the username bucket can be used to lock a user out.
6. **No common-password list**; length 12 and Argon2id are the only defence against a weak password. A follow-up may embed a
   small denylist.
7. **Role and session facts live in the snapshot**, so a role change by the CLI applies within the poll bound, not instantly; a
   too-stale snapshot answers `503` for everyone. Both are deliberate (fail closed without logging everyone out).
8. **Browsers on the same host and port-sharing:** cookies ignore the port; the environment-named cookie (section 3.3) and the
   `Sec-Fetch-Site` rule cover production and staging, but two unrelated apps on one host name could still clobber a plain
   `wl_session`; the `__Host-` form is what the https deployments use.
9. **`tailscale serve` header trust** (what it forwards, whether `Origin` and `Host` pass unchanged) is ADR 0015's to verify; this
   ADR assumes `Origin` passes through, which is what browsers send and a proxy normally does not rewrite.
10. **WebRTC** (spike #341) signals over this listener and so inherits sections 4 and 6; it adds no rule here.

## Owner actions

1. **Approve the new dependencies** (each recorded with `cargo info` and the full `cargo deny` result in the implementing PR, SEC-7,
   SEC-8; none is added by this ADR):

   | crate | version | licence | status |
   |---|---|---|---|
   | `argon2` (RustCrypto) with `password-hash` and `zeroize` features | not observed (not in the local cache); the 0.5 line is expected | MIT OR Apache-2.0 expected, not observed | #292 records version, licence, transitive crates, owners; `deny.toml` allows both expected licences |
   | `rustls`, `default-features = false`, features `ring`, `std`, `tls12` (the Tapo client of ADR 0012 needs `tls12`; the server pins 1.3) | 0.23.46 observed (a 0.24.0-dev line also exists; use the stable one) | Apache-2.0 OR ISC OR MIT, observed; allowed | the stable line; shared with the Tapo client |
   | `ring` | 0.17.14 observed | `Apache-2.0 AND ISC` observed; both allowed | needs a C compiler in the build |
   | `rustls-webpki` | 0.103.16 observed | ISC, allowed | |
   | `rustls-pki-types` | 1.15.1 observed | MIT OR Apache-2.0, allowed | |
   | `untrusted` | 0.9.0 observed | ISC (`cargo deny` passed over it in M2) | |
   | `tokio-rustls` | not observed (not in the cache); the 0.26 line is expected | MIT OR Apache-2.0 expected, not observed | #295 records |
   | `rcgen`, **dev-dependency only**, `ring` feature (test certificates; the alternative is a committed key, which the leak scan would flag) | not observed | MIT OR Apache-2.0 expected, not observed | needed by #295's tests; optional later for `tls init` |

   Not needed: `rustls-pemfile` (PEM parsing is in `rustls-pki-types`), `aws-lc-rs`, an X.509 parser (risk 3), `arc-swap`.
   `webpki-roots` (CDLA-Permissive-2.0, **not** in the `deny.toml` allow list) must not enter the tree: no client verifier is
   built from it.
2. **Migrate the live deployment's config** (#70 instance) to TLS (section 8.8) or to a loopback listener behind `tailscale serve`
   **before** any build containing #287/#295 is deployed there. Agents do not touch it.
3. **Confirm the decisions that differ from the tickets and the 2026-11-28 text:** TLS 1.3 only; ALPN `h2` + `http/1.1`
   (amends #295's "ALPN offers only http/1.1" and ADR 0004's `http1_only`); the CSRF header on **every** UI request including GET
   (amends #297's "never to GET"); the environment-named staging cookie; no plain-HTTP escape hatch for containers.
4. **Install on client devices** the local CA created by the recipe (the operator's step; documented, not built).

## Downstream tasks

Existing tickets, each to receive an "Amended by ADR 0009" section. **#297's acceptance text "never to GET" contradicts ruling R2
and must be corrected there.**

| ticket | what this ADR fixes for it |
|---|---|
| #287 core config keys | section 8.2: `api.tls_cert_file`, `api.tls_key_file`, `api.allowed_origins`, `api.hsts_max_age_secs`, `auth.session_idle_secs`, `auth.session_absolute_secs` (plus ADR 0010's `ui.assets_dir`, `service.environment`); the non-loopback-needs-TLS refusal, the wildcard-needs-origins refusal, idle <= absolute; the `secure_origin` truth table of section 8.7 as a literal table test; origin-entry grammar |
| #290 core domain | `Role`, `Username` (section 2.2), `Principal` and its key, session expiry at the exact ms, the **throttle policy** (section 5: 5 / 20 / 60 per 15 min, bounded maps, proptest), the PHC newtype with redacting `Debug`, the **pure snapshot verdict** (section 7), the `Origin` normaliser and comparison (section 4.2, table tests), `secure_origin` |
| #291 index | section 2.7 DDL and migration (existing tokens to `viewer`), the second read-only handle and `data_version` poll (risk 2), `prune_expired(now)`, the `EXPLAIN QUERY PLAN` and schema assertions |
| #292 api codec and routes | Argon2id parameters and bounds (2.4), dummy verification, 2-permit semaphore, cookie exactly as 3.3, bootstrap body 6.4, login rules (Origin required, JSON only, 4 KiB, `insecure_transport`), error codes 6.3, throttle wiring and the log line, `password`/`Cookie` never in trace |
| #293 auth layer | order 6.1, route table 6.2 and its loop test, the cache consumer and 2 s deadlines (section 7), CSRF/Origin/`Sec-Fetch-Site` (section 4), clearing the cookie, the mutation checks, extending the sensitive-header layer to `Cookie`, `Set-Cookie` and the CSRF header |
| #294 cli users | `user add/list/passwd/disable/role`, first admin only here, stdin/TTY passwords, `token create --role`, deletion of sessions |
| #295 TLS listener | sections 8.1 to 8.6: loading and caps, key mode check, TLS 1.3 only, **ALPN `h2` + `http/1.1`**, handshake timeout, reload (`SIGHUP` and 60 s fingerprint), health-probe TLS without verification, `rcgen` tests; shares #344's connection bounds |
| #297 UI login | the CSRF header on **every** request, the bootstrap body, `ui_bundle`, no web storage, return-route rule (ADR 0010 section 9) |
| #329 deploy | no port number is decided here; both projects follow section 8.1, mount their own certificate and key, and use distinct cookie names (3.3); the recipe and migration steps in `docs/deploy.md` |
| #387 | the reload of section 8.6 is what a `tailscale cert` renewal needs |
| #383 | the loopback plain listener behind a fake TLS proxy: table row 3 of section 8.7 |
| ADR 0007 tasks (#313), ADR 0008 tasks (#304, #302) | the `Origin` rule 4.2, principal keys, the cache-backed re-validation of section 7, the `403`/`429`/`503` vocabulary; no WebSocket accepts a credential in the URL |
| ADR 0014 (#345), ADR 0015 (#372, #388) | `mode` in health and the reserved bootstrap key (6.4, 6.5); `trusted_proxies` and the tailnet class (8.8); #388 adds the back-references |

## Appendix A: Argon2id bench and certificate recipe (synthetic data only)

`bench.py` (run as `python3 -I bench.py` from a `mktemp -d` directory under the scratchpad; the directory was deleted):

```python
import time, statistics
from cryptography.hazmat.primitives.kdf.argon2 import Argon2id
salt = bytes(range(16))
pw = b"correct horse battery staple (synthetic)"
for m_kib, t, p in [(19456,2,1),(46080,1,1),(65536,2,1),(65536,3,1),(65536,3,4),(131072,3,1)]:
    xs = []
    for _ in range(15):
        s = time.perf_counter()
        Argon2id(salt=salt, length=32, iterations=t, lanes=p, memory_cost=m_kib).derive(pw)
        xs.append((time.perf_counter() - s) * 1000)
    xs.sort()
    print(f"m={m_kib//1024}MiB t={t} p={p} median={statistics.median(xs):.0f}ms min={xs[0]:.0f}ms max={xs[-1]:.0f}ms")
```

The local CA and leaf (all in one private directory, `umask 077`; the names are placeholders, put **every** name and address
the browser will use in the SAN):

```sh
openssl ecparam -name prime256v1 -genkey -noout -out ca.key
openssl req -x509 -new -key ca.key -sha256 -days 3650 -subj "/CN=Wardenlens local CA" \
  -addext "basicConstraints=critical,CA:TRUE,pathlen:0" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca.crt
openssl ecparam -name prime256v1 -genkey -noout -out server.key
openssl req -new -key server.key -subj "/CN=nvr.example" -out server.csr
printf 'basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:nvr.example,IP:192.0.2.10\n' > ext.cnf
openssl x509 -req -in server.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 397 -sha256 -extfile ext.cnf -out server.crt
openssl verify -CAfile ca.crt server.crt        # server.crt: OK
```

`ca.crt` goes to every client's trust store; `server.crt` and `server.key` (mode 0600) are the two config paths; `ca.key` is
kept elsewhere. `server.key` is a SEC1 `EC PRIVATE KEY`, which the `ring` provider loads (M2).

## Appendix B: rustls prototype (`proto/src/main.rs`, `Cargo.toml` as in M2; built `--offline`, deleted afterwards)

```toml
[package]
name = "tlsproto"
version = "0.0.0"
edition = "2021"
publish = false
[dependencies]
rustls = { version = "=0.23.46", default-features = false, features = ["ring", "std", "tls12"] }
[workspace]
```

```rust
use std::io::Cursor;
use std::sync::Arc;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};

fn certs(p: &str) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_file_iter(p).unwrap().map(|c| c.unwrap()).collect()
}
fn pump(c: &mut ClientConnection, s: &mut ServerConnection) -> Result<(), String> {
    for _ in 0..20 {
        let mut buf = Vec::new();
        while c.wants_write() { c.write_tls(&mut buf).unwrap(); }
        if !buf.is_empty() { s.read_tls(&mut Cursor::new(buf)).unwrap(); s.process_new_packets().map_err(|e| format!("server: {e}"))?; }
        let mut buf = Vec::new();
        while s.wants_write() { s.write_tls(&mut buf).unwrap(); }
        if !buf.is_empty() { c.read_tls(&mut Cursor::new(buf)).unwrap(); c.process_new_packets().map_err(|e| format!("client: {e}"))?; }
        if !c.is_handshaking() && !s.is_handshaking() { return Ok(()); }
    }
    Err("no progress".into())
}
fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let chain = certs(&format!("{dir}/server.crt"));
    let key = PrivateKeyDer::from_pem_file(format!("{dir}/server.key")).unwrap();
    let signing = provider.key_provider.load_private_key(key).unwrap();
    let ck = rustls::sign::CertifiedKey::new(chain.clone(), signing);
    println!("keys_match(good) = {:?}", ck.keys_match());
    // mismatched key
    let other = PrivateKeyDer::from_pem_file(format!("{dir}/ca.key")).unwrap();
    let bad = rustls::sign::CertifiedKey::new(chain.clone(), provider.key_provider.load_private_key(other).unwrap());
    println!("keys_match(mismatch) = {:?}", bad.keys_match().is_err());
    let mut sc = ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13]).unwrap()
        .with_no_client_auth()
        .with_single_cert(chain.clone(), PrivateKeyDer::from_pem_file(format!("{dir}/server.key")).unwrap()).unwrap();
    sc.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let sc = Arc::new(sc);
    for (label, roots_from, alpn, name) in [
        ("CA root, offers h2+h1", "ca.crt", vec![b"h2".to_vec(), b"http/1.1".to_vec()], "nvr.example"),
        ("CA root, offers h1 only", "ca.crt", vec![b"http/1.1".to_vec()], "nvr.example"),
        ("CA root, wrong name", "ca.crt", vec![b"http/1.1".to_vec()], "other.example"),
        ("CA root, IP SAN", "ca.crt", vec![b"http/1.1".to_vec()], "192.0.2.10"),
        ("leaf as root (self-signed style)", "server.crt", vec![b"http/1.1".to_vec()], "nvr.example"),
    ] {
        let mut roots = RootCertStore::empty();
        for c in certs(&format!("{dir}/{roots_from}")) { let r = roots.add(c); if let Err(e) = r { println!("  roots.add({roots_from}) failed: {e}"); } }
        let mut cc = ClientConfig::builder_with_provider(provider.clone()).with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12]).unwrap()
            .with_root_certificates(roots).with_no_client_auth();
        cc.alpn_protocols = alpn;
        let mut c = ClientConnection::new(Arc::new(cc), ServerName::try_from(name.to_string()).unwrap()).unwrap();
        let mut s = ServerConnection::new(sc.clone()).unwrap();
        match pump(&mut c, &mut s) {
            Ok(()) => println!("{label}: OK version={:?} alpn={:?}", c.protocol_version(), c.alpn_protocol().map(|p| String::from_utf8_lossy(p).into_owned())),
            Err(e) => println!("{label}: FAIL {e}"),
        }
    }
    // TLS1.2-only client against TLS1.3-only server
    let mut roots = RootCertStore::empty(); for c in certs(&format!("{dir}/ca.crt")) { roots.add(c).unwrap(); }
    let cc = ClientConfig::builder_with_provider(provider).with_protocol_versions(&[&rustls::version::TLS12]).unwrap().with_root_certificates(roots).with_no_client_auth();
    let mut c = ClientConnection::new(Arc::new(cc), ServerName::try_from("nvr.example".to_string()).unwrap()).unwrap();
    let mut s = ServerConnection::new(sc).unwrap();
    println!("TLS1.2-only client: {:?}", pump(&mut c, &mut s));
}
```
