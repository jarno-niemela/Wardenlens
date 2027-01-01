# 0009. UI authentication, roles, CSRF and mandatory TLS off loopback

- Status: proposed
- Date: 2026-11-29
- Ticket: #275 (epic #17)
- Consumed by ADR 0013 (#279): sections 1 (a viewer token for the staging restream), 3.3 (staging cookie name), 6.4 (`environment` badge) and 8 (TLS, `allowed_origins` with the staging port); no change to this ADR, except that risk 8 now points to ADR 0013, which gives staging **its own host name** (not a subdomain of production's) so the shared-host-name cookie exposure does not arise between the two instances.
- Amended by: #418 (sections 5.1, 5.2, 6.3 and 7, Consequences and risk 11: who computes a store step's deadline, writes on every route, the snapshot that ages out during a login, the flush duration, what #410 closed), #420 (request-path busy timeout, pre-auth reserve, download deadline), #404 (login admission charge, store-step bounds, timed lock, rehash, blocking-thread bound; Appendix C, "Amendment #404" rounds 1 to 5)
- Amended by #919: sections 2.2, 4.2, 5.3 and 9 (the name is trimmed, the referrer policy of requests, the log line of a login refused before the password check)
- Amended by: **ADR 0016 (#496)**: Options item 5 "Crypto provider" (section C.5 of the tickets) and Owner action 1 (the rustls provider, its feature
  guard and the `aws-lc-rs`/`aws-lc-sys` ban) are superseded: the provider is `aws_lc_rs`, because only it has the hybrid group `X25519MLKEM768`.
- Amended by ADR 0020 (#876): sections 1, 2.6, 3.3 to 3.6, 5 (passkey logins and the fresh check use this throttle too), 6.2, 7 (a write of `last_seen_ms` moves `expires_at_ms` with it), 8.2 and Consequences (users and API keys over the web, a login that lasts while it is used, what ends a login, rights of
  keys, passkeys). Where a sentence was replaced it is corrected in place; the rules are in ADR 0020 only.
- Amended by ADR 0022 (#948): sections 6.2 (access `Control`) and 6.4 (`control_cameras` in the session answer); ADR 0022 section 4.
- Amends: ADR 0004 section 9 (API authentication, "no roles in v1", "no cookies", "no TLS in v1", the bind rules). ADR 0002 is not
  amended (it records camera protocols and says nothing about the API's own authentication); the back-reference is in ADR 0004 only.
- Amended by ADR 0015 (#372): sections 5.3, 8.1, 8.7 and 8.8 and open risks 5 and 9 (the proxy listener `remote.proxy_listen`, its own peer key, HSTS unconditional on it, `trusted_proxies` must not hold loopback with `remote.access = "tailscale"`, the mode ceiling on the bind; ADR 0015 sections 1 to 4).
- Owns: cross-ADR rulings R1 (the `Origin` rule and its keys), R6 (`Secure` and HSTS) and the CSRF header of R2. ADR 0007, 0008 and
  0010 cite them. Defers to: ADR 0014 (operating modes, spike #345) and ADR 0015 (Tailscale, spike #372), which are named, not
  decided, here.
- Filled in by ADR 0012 (#278): the section 6.2 row "camera-change and vendor-account routes" is the route list of ADR 0012 section 10 (all `Admin`; CSRF `Always` on unsafe methods and `Never` on `GET`, the same reading as the table's other rows). The `tls12` remark of Owner action 1 (the Tapo client needs `tls12`) is superseded: ADR 0012 section 6.2 makes the Tapo connector TLS 1.3 only unless a recorded measurement says otherwise (the cargo feature stays for that case).
- Consumed by ADR 0014 (#345): the reserved bootstrap key `mode` (6.4) and the health field `mode` (6.5) are taken; the TLS rule of 8.1 is layered under the inbound admission of ADR 0014 section 3. No other change.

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

   > **Superseded by ADR 0016 (#496, accepted 2026-12-04):** `ring` has no ML-KEM, so it cannot
   > offer the post-quantum key exchange the epic #495 needs; the chosen provider is **`aws_lc_rs`** (rustls `default-features = false`,
   > features `aws_lc_rs`, `std`, `tls12`), `ring` stays for HMAC only, and the policy lives in a new crate `wardenlens-tls`. The text
   > above is the 2026-11-29 decision and is kept for the record.

## Decision

### 1. Principals and roles

- Two roles, `admin` and `viewer`, stored as small integer codes (`viewer` = 1, `admin` = 2, `CHECK (role IN (1, 2))`, an
  unknown code is a typed error, never a default). `admin` can do everything `viewer` can.
- A **principal** is `Session { user_id, role, session_id_digest }` or `Token { token_id, role }`. The **principal key**, used by
  the per-principal caps of ADR 0007 section 9 and ADR 0008 section 7, is the user id for a session and the token id for a token of
  the host; all keys of one user share one principal of their own (ADR 0020 section 6).
- Tokens gain a role. The token codec of ADR 0004 (`wl_<id>_<secret>`, SHA-256 of the secret) is **unchanged**; the role is a
  column, not part of the token. Existing rows migrate to `viewer`. `wardenlens token create` gains `--role admin|viewer`,
  default `viewer`. **A token can never mint tokens**; users make API keys over the web with a session (ADR 0020 section 6, which also replaces the role of a token by permissions, cameras and an owner). The first mutating routes
  of this epic use sessions or an explicitly created `admin` token.
- A user has one role. Role changes and disabling happen through the CLI (section 2.6) or an admin's session (ADR 0020 section 4). Those of the CLI reach a running server
  through the cache (section 7) within its bound.
- `viewer` reads cameras, recordings, storage, events and live video, and reads and writes **its own** preferences. `admin`
  additionally changes cameras and vendor accounts. The exact set is the route table (section 6.2).

### 2. Users and passwords

1. **Storage.** The password hash lives in the **index** (a PHC string), not in the vault: it is not reversible and is not a
   secret the service must replay, which is what the vault of ADR 0006 is for. A copy of the index does not yield passwords, only
   a 64 MiB-per-guess cracking job. (The Tapo cloud password of ADR 0012 is a replayed secret and goes to the vault.)
2. **Username** (core, `Username::parse`): 1 to 32 bytes of `[a-z0-9._-]`, first character `[a-z0-9]`. Uppercase is **refused at
   creation** (never silently lowered; `POST /api/v1/users` trims white space like the login, #879); the login route trims (white space) and then lowercases (ASCII) the submitted name before parsing and treats a name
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
     `v=19`; `m <= 131072` KiB (128 MiB), `t <= 10`, `p <= 4`. A stored hash outside the bounds (or unparsable) is a typed error
     in the log, the user cannot log in, **and the request still runs the dummy verification and returns the same `401`**, so
     it is not distinguishable from a wrong password (section 2.5).
   - **Accepted timing oracle:** after the constants are ever raised, a user whose stored hash still has the older parameters
     verifies in a different time from the dummy (current parameters), so such a user is distinguishable from an unknown one
     until their next login rehashes them. This is accepted (the throttle bounds probing, the window exists only after a
     parameter change) and stated here.
   - **Rehash on login:** a successful login whose stored parameters differ from the current constants rewrites the hash
     (best effort: **a failure, a lock timeout or a busy store is logged and ignored, the login still succeeds** and the job continues
   to the session insert, section 5.2; the next login retries).
   - **Concurrency:** verifications run on the blocking pool behind a **weighted** semaphore of **2 units of 64 MiB** (at most
     128 MiB at once). A verification takes `ceil(m / 64 MiB)` units: 1 for the current parameters, up to 2 for the largest
     stored legacy parameters the bounds allow, so the memory bound holds whatever the index contains. A request waits for
     its units at most **2 s**, and **at most 4 logins may wait beyond the 2 units**: a fifth waiter answers at once
     `503 unavailable` with `Retry-After: 5` and takes no hash. **The login admission of section 5.1** (8 login slots taken
     before the body is read, a 2 s body deadline, one login request in flight per peer key, and a charge of one peer-scope failure
     for every admitted login that never reaches a verification) bounds the login flood **before** it reaches
     this queue; the residual, **8 of the 64 in-flight request slots of ADR 0004 section 9, each for a bounded time**, is stated
     there. A wait that times out is also `503`. The throttle **reserves before** the permit, so a flood of failures is stopped by
     the throttle, not by this queue.
   - **Rehash** (above) runs **inside the same blocking job**, never as a separate later task: its hash computation runs while the
     job still holds its units, so it cannot add concurrent hashes. **The units are released as soon as the last hash of the job
     is computed, before the first store step** (the timed lock wait, the busy timeout, the writes of section 5.2), so a wedged
     index never pins hash units.
   - The password is held in a `SecretString` (secrecy 0.10.3, already in the workspace) and the Argon2 memory is zeroised (the
     `argon2` crate's `zeroize` feature); neither appears in `Debug` or trace output (SEC-6).
5. **Equal-cost failures.** An unknown user, a name that does not parse, a disabled user, a wrong password and a password over
   256 bytes all return the same `401` and **each runs exactly one Argon2id verification** (against a dummy hash made at start-up
   with the current parameters; an out-of-bounds stored hash counts as one of these cases). The test counts verifications through a seam; it does not time them.
6. **User management** is done by an admin's session over the API (ADR 0020 section 4) or on the host, where it stays the way back in: `wardenlens user add <name> --role admin|viewer`, `user list`, `user passwd
   <name>`, `user disable <name>`, `user delete <name>`, `user role <name> admin|viewer`, and `auth rotate-csrf-key` (task #294). Passwords come from a TTY prompt or stdin, never
   argv. **The first admin exists only because someone ran `user add --role admin` on the host**; there is no setup page, no
   default account and no way for a token to create a user. `passwd`, `disable`, `delete` and a role change delete the user's sessions in the same transaction (all cases: ADR 0020 section 2). `delete` removes the row (ids are
   never reused, `AUTOINCREMENT`); the `ON DELETE CASCADE` below only fires with `PRAGMA foreign_keys = ON`, which the index
   must set on **every** connection (ADR 0005 section 5 pragma list; #291 adds it and tests the cascade), and the command also
   deletes the sessions explicitly in the same transaction so it does not depend on the pragma.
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
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            created_at_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL)
   auth_keys(id INTEGER PRIMARY KEY CHECK (id = 1), csrf_key BLOB NOT NULL CHECK (length(csrf_key) = 32))   -- section 3.2
   auth_generation(id INTEGER PRIMARY KEY CHECK (id = 1), n INTEGER NOT NULL)          -- section 7
   -- index on sessions(user_id); ALTER TABLE api_tokens ADD COLUMN role INTEGER NOT NULL DEFAULT 1 CHECK (role IN (1, 2))
   -- triggers bump auth_generation.n on: INSERT, UPDATE and DELETE of users; INSERT and DELETE of sessions (not last_seen
   -- updates); INSERT and DELETE of api_tokens and UPDATE OF revoked, role, digest (not last_used_at_ms); UPDATE of auth_keys
   ```

   No column holds a plaintext session id, a CSRF token or a password (a schema assertion tests it). The index crate stays plain
   data access; it never hashes or compares a secret (ADR 0004).

### 3. Sessions

1. **Id.** 32 bytes from `getrandom`, unpadded base64url, exactly 43 characters. The store keeps `sha256(id bytes)` only (256
   bits of entropy, so a fast hash suffices, as for tokens). Constant-time compare (`subtle`).
2. **CSRF token.** `csrf = base64url(HMAC-SHA256(csrf_key, "wardenlens-csrf-v1" || session id bytes))`, 43 characters. It is
   **derived, not stored**: the server recomputes the check from the session cookie on every request with `ring::hmac::verify` (a constant-time compare of
   the presented tag; no hand-written compare), so
   it can be returned by the login and bootstrap bodies although only `sha256(id)` is stored, and the session table has no
   CSRF column. It is one-way (knowing it does not reveal the session id), fixed for the life of the session, and never put in
   a cookie. **The key** `csrf_key` is 32 bytes from `getrandom`, **per install**, created on first start
   (`INSERT OR IGNORE`) in the index table `auth_keys` and loaded into the cache snapshot (section 7); it is not a vault
   secret: without a session id it derives nothing, and a holder of the id already has the session. **Rotation:**
   `wardenlens auth rotate-csrf-key` is a plain `UPDATE` of the one row (the row exists from first start); every CSRF token changes, the running server picks it up through
   `auth_generation` (section 7), and the UI re-fetches the bootstrap on a `403 csrf_failed` (it shows an error, it does not
   replay an unsafe request). A `GET` is repeated once with the new token; the media `GET`s (`clip`, `recap`, live HTTP), which
   are the only `GET`s the server refuses that way, are fetched raw by the page and recover the same way (#666): one bootstrap
   re-fetch carrying the refused request's token, one repeat with the re-fetched token, a `401` of either ending the session the
   request was made under. The re-fetched bootstrap is adopted only while the page still holds the token the request carried;
   when two recoveries overlap and a newer sign-in lands between them the older adopt may stand until the next media `GET` or unsafe call (JSON `GET`s are never refused for the token; the server follows
   the cookie, so authorisation is unaffected), and the next of those refused `csrf_failed` re-fetches and adopts the cookie's truth. A tile's
   repeat carries the re-fetched token too (#672), so the overlap does not fail it for good. HMAC is `ring::hmac` (ring is already in the tree for TLS, so no `hmac` crate is added). Tests:
   the derivation is fixed by a literal test vector; the check goes through `ring::hmac::verify`; a token of another session or of the old
   key is `403`.
3. **Cookie** (exact; the name depends on R6 and the environment, section 8.7):
   - secure origin: `Set-Cookie: __Host-wl_session=<id>; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=<seconds to absolute expiry>`
   - not secure (plain loopback only): `Set-Cookie: wl_session=<id>; Path=/; HttpOnly; SameSite=Strict; Max-Age=<same>`
   - when `service.environment` is `staging` the name is `__Host-wl_staging_session` / `wl_staging_session`: **cookies are
     scoped by host, not port**, so a production and a staging listener on the same host name would otherwise overwrite each other's
     session (ADR 0013, task #329).
   - Without an absolute limit `Max-Age` is 400 days; `GET /api/v1/session` sends the cookie again (ADR 0020 section 1).
   - No `Domain` attribute (the `__Host-` prefix forbids it and it keeps the cookie host-only), no `Expires`, no other cookie.
   - **Reading:** all `Cookie` header **fields** are read (`get_all`; HTTP/2 sends cookie crumbs as several fields, RFC 9113
     section 8.2.3) and joined with `; `. The total is at most 4096 bytes and 64 pairs across every field, and the request must
     carry **exactly one** cookie with our name across all fields; a duplicate name (cookie tossing, including one split across
     two crumbs), an oversized total or a malformed pair is "no credential" (`401`) **without a clearing `Set-Cookie`**: a
     clearing header would delete the user's genuine cookie at the attacker's request. The value must be 43 characters of the
     base64url alphabet before any lookup. A test sends the same cookie in two `cookie` fields.
4. **Expiry** (checked at every request and by the cache): **idle** (`auth.session_idle_secs`) and **absolute** (`auth.session_absolute_secs`). Defaults (400 days, none), ranges and how
   `expires_at_ms` holds both are in ADR 0020 section 1, which replaces 12 h and 7 days. Whichever comes first ends the session, at the exact millisecond (`now >= limit` is expired).
   `last_seen` is advanced in memory by authenticated REST requests (not by the 30 s re-validations of long-lived responses, which are
   read-only per ADR 0007 section 9 and ADR 0008 section 6) and **persisted at most once per 60 s per session** by **one background flusher** (section 7), off the request
   path; a lost write only makes expiry earlier, never later. The UI's periodic REST calls keep a wall display alive; an open
   socket alone does not.
5. **Fixation and rotation.** Login always mints a fresh id and CSRF token; a session cookie sent with the login request is
   revoked **if it is the single valid cookie of that name**, **inside the login's own insert transaction** (5.2: the same transaction inserts the new session and deletes the presented one, never a separate store call); with duplicates (section 3.3) none is revoked. `Public` routes
   (health, login) **ignore credentials entirely**: an expired, revoked or malformed cookie on a login is never a `401` and never
   clears anything. **At most 8 sessions per user** (the least recently used is deleted when a ninth is created, ADR 0020 section 1) and 512 in total.
6. **End of a session:** `DELETE /api/v1/session` (logout; deletes the row, answers `204` and the same cookie with `Max-Age=0`);
   the other events of ADR 0020 section 2; expiry. An expired or revoked session presented on a request gets `401`, which does not
   clear the cookie (ADR 0020 section 2). Expired rows are pruned by an explicit `prune_expired(now)`: **once an hour as a step of the flusher's closure** (section 7; no timer of its own) and inside the login's insert transaction (5.2).
7. **Cache-Control and logging.** Every `/api/` response is `no-store` (ADR 0010). The request-side
   `SetSensitiveRequestHeadersLayer` already marks `Authorization`, `Cookie` and `Proxy-Authorization` (`lib.rs`, #118). #293
   adds `X-Wardenlens-Csrf` to that list and a **response-side** `SetSensitiveResponseHeadersLayer` for `Set-Cookie`, **inside**
   `TraceLayer` (a response passes outward, so the marker must be applied before the trace layer sees it; #293 round 3), and tests that none of them appears in trace output.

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
  `scheme://host[:port]` with nothing else, or more than one `Origin` header is `403 origin_not_allowed`. The UI sends its requests with the
  referrer policy `same-origin`, because under the page's `no-referrer` the Fetch standard turns the `Origin` of a `POST`, `PUT` or `DELETE` into
  `null` (#919); `null` stays refused, because a sandboxed frame or any page that hides its origin sends the same.
- **A cookie-authenticated unsafe method (`POST`, `PUT`, `PATCH`, `DELETE`) and a cookie-authenticated WebSocket upgrade
  REQUIRE `Origin`**; its absence is `403 origin_not_allowed`. A bearer-token client may omit it. The login `POST /api/v1/session`
  (unauthenticated, so the cookie rule above does not apply) also requires `Origin`: it is the login-CSRF defence.
- **`Sec-Fetch-Site`**, when present on a cookie-authenticated request, must be `same-origin` or `none`; `same-site` (another
  port of the same host) and `cross-site` are `403 csrf_failed` (ADR 0008 section 6 rule 3). It is never relied on alone.
- Unit tests are table-driven over scheme x host case x default-port spelling x `null` x duplicate header x IPv6 x trailing
  garbage; expected values are written literally in the table (TEST-8).

**4.3 The CSRF header (R2, owned here).**

- Name **`X-Wardenlens-Csrf`**; value the 43-character CSRF token of the session (section 3.2), recomputed from the cookie and compared in
  constant time.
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

**4.4 Cookies are issued only where it is safe.** Every peer address is **canonicalised first** (`IpAddr::to_canonical`, so
`::ffff:127.0.0.1` becomes `127.0.0.1` and `::ffff:192.0.2.1` becomes `192.0.2.1`) before the loopback test below, before the
ADR 0008 section 8 classing and before any throttle key (section 5); table tests cover the mapped forms for both uses. Login
(the only place a cookie is minted) is refused with `403 insecure_transport` unless the connection is TLS **or** the
canonical TCP peer is loopback (the loopback listener and `tailscale serve`
cases). Config load already forbids a plain non-loopback listener (section 8.1), so this is the second line: it makes a wiring
bug (a plain listener on a LAN address) fail closed instead of issuing a cookie in clear.

### 5. Login admission and throttle (pure policy in core, `now` is an input)

**5.1 Admission (before the body is read).** The login route is `Public`, so the layer matches it first and ignores
credentials (section 6.1). **Checked from the request head alone, before admission (a refusal here holds no slot, no per-key
guard and charges nothing, because it costs the server no more than the head parse):** the `Origin` rule of 4.2
(`403 origin_not_allowed`), `insecure_transport` (`403`), `Content-Type: application/json` (`415`) and `Content-Length`
(required and a decimal number, otherwise `400 bad_request`; a declared length over **4096** is `413 payload_too_large`, so a
body past 4 KiB cannot be trickled after admission; the body read still enforces 4096 bytes as a second line and a breach is
`413`). **A snapshot that is too stale (not refreshed for 300 s, section 7 rule 4) is `503 unavailable` (`Retry-After: 5`) before
admission as well, uncharged and holding no slot**: the login reads the user from the snapshot (5.2), so it has nothing
trustworthy to read. Only a head that passes these takes admission. Before the request body is read it takes **two guards together**: one of **8 login slots** (a
counter: at most 8 login requests are in flight at once) and **one in-flight-login-requests count for its peer key** (an
atomic per-key counter, **at most 1** per key, the key of 5.3; loopback has its own single key). **This counter is not the
throttle's "pending attempts"** of 5.2 (which counts reservations and exists only after the body is parsed); it is a separate
atomic taken with the slot and released with it, so two requests cannot race through a check-then-act. **Then, still before reading the body and without reserving anything, it peeks the peer scope of 5.3** (non-loopback only; loopback
is soft): if that peer key is **already at its hard limit of 20 failures** in the window, the answer is an immediate **`429
too_many_attempts`** with that scope's `Retry-After`, and the slot and the per-key guard are released at once. This is what makes
the 408 failure below bite: without it a key whose slow bodies have exhausted its 20 failures would still be admitted and could
keep holding a slot for 2 s per request, and it also covers a body that completes at about 1.9 s only to be refused. The body must
arrive within **2 s of the request head**; a body that does not is `408`, the guards are freed and **one failure is recorded in the peer
scope of 5.3 only** (no username is known). The slot and the per-key count cover the body read, the throttle, the hash queue, the
hash, the rehash and the session insert; **at the spawn of the blocking job the slot guard, the per-key guard, the hash permit
and the reservation move into it** (5.2); **the hash permit is released after the job's last hash, before its store steps
(2.4), and the other three when the job ends**, whatever the client does.

**The unverified-login charge (the admission is a drop guard).** The slot, the per-key guard and a `charge` flag are one value,
`LoginAdmission`, created at admission **armed** and holding the throttle's clock. **When it is dropped armed it records one
failure in the peer scope of 5.3 only** (`record_peer_failure(now, peer_key)`; no username is involved; the loopback key is
soft, so it records there too) **and only then releases the per-key guard and the slot**, so the next request from that key
already sees the charge (a test, below). It is **disarmed in exactly three ways**: (a) **the job is spawned** (verification starts there): the guard moves into
the blocking job (5.2), which owns the outcome from then on (a wrong password's `commit_failure` already counts in the peer
scope, so there is never a double charge); (b) the login ends in a **server-side `503`** after admission (the hash queue is full,
or the 2 s wait for hash units timed out: **both are uncharged**; **the snapshot passed 300 s after the admission**, below; a store error happens inside the job, already disarmed, and is
released, never charged, 5.2); (c) **the admission peek's own `429`** (below). **Every other end is charged**, because it held a slot and never reached a verification:
`408`; `400` (malformed body, unknown or missing key, not UTF-8) however late in the 2 s it is answered; a `413` from the
read limit; **a `429` from `try_reserve` after the body (the pair scope, the username ceiling or any other scope)**; and **a
client reset or close at any point before the job is spawned** (the reservation is then
released and the guard charges; **the wait for hash units is not before the spawn, it runs inside the job: Amendment #446**). The admission peek's own `429` is answered with the guard **disarmed** (the guards are released
at once), so it charges nothing: that refusal costs the server no slot time. **A snapshot that ages out
during a login (amended by #418):** the snapshot is 299 s old at the head, so the login is admitted, and 301 s old when the user is read
from it after the body. The answer is the same `503 unavailable` (`Retry-After: 5`), the reservation is released and the admission is
disarmed: the server's refresher failed, not the client. A body refused before that read (`400`, `408`, `429`) is charged as always. Test,
with form B: exactly this case leaves the peer count unchanged and nothing pending; form A has it for a failed user read
(`a_user_read_failure_is_503_releases_the_slot_and_charges_nothing`). **The `408` failure of this section is the guard's
charge, not a second record**: a `408` adds exactly one peer failure, and the #292 test asserts the count is exactly n after n
attempts. **Drop order:** the `Reservation` has its own drop-release (it removes its pending count, 5.2) and is dropped
**before** the admission, so the charge is recorded with the reservation already gone, and only then the per-key guard and the
slot are freed (a dropped future therefore never leaves a pending count behind and never double counts). This is what makes "each key can
hold a slot for 20 x its hold time per window" true for **every** way of occupying a slot without a password check.
`Origin`, `Content-Type` and `Content-Length` are checked **before** admission (above) so that a cheap refusal never takes a
slot at all. **Beyond any limit the answer is immediate and takes no hash: `429 too_many_attempts` (the admission peek of the peer scope),
or `503 unavailable` with `Retry-After: 5` (no slot, the key already has a request in flight, a full hash queue of section
2.4).** This is a different limit from the ADR 0004 section 9 `ConcurrencyLimit` of 64, whose permit is
taken before authentication.

**Residual, stated honestly.**
- A login flood can hold **at most 8 of the 64 in-flight slots**; an API request is never starved by it. **The hold time of one
  slot, with the numbers** (every step has its own bound; the sum is the worst case):

  | step | bound |
  |---|---|
  | body read | 2 s from the head |
  | wait for hash units (queue of 2 running + 4 waiting) | ceiling 2 s; units are held only while hashing (released before any store step, 2.4), so at the current parameters a waiter waits at most 2 rounds of 0.2 s = 0.4 s |
  | verification | 0.2 s at the current parameters; about 1.4 s for a stored legacy hash at the largest bounds of section 2.4 |
  | new hash for the rehash (legacy hash only) | 0.2 s at the current parameters, computed while the job still holds its units |
  | rehash step (legacy hash only) | timed lock wait 2 s + auth-path `busy_timeout` 0.5 s = **2.5 s** (5.2) |
  | session insert step | timed lock wait 2 s + 0.5 s = **2.5 s** |

  - **Worst case, legacy hash with a rehash: 2 + 2 + 1.4 + 0.2 + 2.5 + 2.5 = 10.6 s** (the store steps are charged their lock wait and the 0.5 s auth-path busy timeout of 5.2, not ADR 0005's 5 s).
  - Current parameters (no rehash): 2 + 2 + 0.2 + 2.5 = 6.7 s. **The job itself** (verify, rehash, insert, from the spawn) is at
    most 1.4 + 0.2 + 2.5 + 2.5 = **6.6 s**; the request future's 10 s deadline on it (5.2) is a backstop above that.
- **Slow bodies, resets, malformed bodies and aliases.** Each peer key can hold only one slot, so holding all 8 takes 8 distinct
  keys. **Every** admitted login that ends without a verification, not only a `408`, costs its key one of its 20 failures per
  15 minutes (the unverified-login charge above), and a verified wrong password costs one as well. **With the admission peek, a
  key can therefore start at most 20 slot-holding logins per window**, and then is answered `429` without a slot.
  **Arithmetic, as a formula of the measured hash median h** (0.2 s here; #292 records its own median, 2.4, and **restates this
  paragraph with the measured number**, since the Rust crate may be slower). An unverified login holds a slot at most **2 s** (a body
  finished at 1.95 s then refused `400`, a reset at 1.95 s, a post-body `429`: all answered at once after the body); a verified wrong
  password at most 2 s body + 2 rounds of h in the queue + its own hash h = **2 + 3h s**, the larger of the two (h = 0.2 s: 2.6 s). A key
  therefore supplies at most 20 x (2 + 3h) s of slot time per 15-minute window. A sustained denial needs all 8 slots busy for 900 s =
  7,200 slot-seconds, so it needs **keys = 7,200 / (20 x (2 + 3h)) = 360 / (2 + 3h)** distinct IPv4 addresses or IPv6 /64s, each used
  at full tilt with no gaps: **h = 0.2 s gives 138.5 (about 135 to 140); h = 0.4 s gives 112.5; h = 0.6 s, the top of the accepted
  band, gives 94.7.**
  **Measured in #292 (Rust `argon2` 0.5.3, `opt-level = 3`, this host, 10 runs):** h = **0.16 s** (154 to 192 ms over two runs;
  median about 157 to 170 ms), inside the 100 to 600 ms band. Restated with it: a verified wrong password holds a slot at most
  2 + 3h = **2.48 s**, a key supplies 20 x 2.48 = 49.6 s of slot time per window, and the sustained denial needs
  360 / 2.48 = **about 145 distinct addresses** (h = 0.2 s above gave 138.5). The legacy verification at the largest bounds
  (m = 131,072 KiB, t = 10, p = 4) measured **L = 0.95 s** for the verification alone (1.10 s with the rehash hash): the legacy
  floor is 900 / 0.95 / 20 = 47 charged-saturation keys plus the 3 slot-holders, **about 50** (about 44 at L = 1.1 s).
  **The legacy floor, after a parameter raise only.** While stored hashes with the older, largest parameters remain (L = 1.4 s each,
  both units, so one legacy verification at a time) an attacker can keep the hash queue saturated with **charged** legacy
  verifications: a window holds 900 / L = 643 of them, which costs 643 / 20 = 32.2 keys (and 643 / 100 = 6.4, so 7 legacy usernames,
  for the username ceiling; with L = 1.1 s it is 41 keys). A saturated queue answers every further login with a queue-full or
  hash-wait-timeout `503`, which is **uncharged**, and those logins each hold a slot for up to 4 s (2 s body + 2 s wait) from keys
  that never fill their 20, so about 3 more keys hold the other 3 slots (a saturated queue holds 5: one legacy job running, 4 waiting). **The floor in that scenario is about 35 to 48 keys** (900 / L / 20 = 32 to 45 charged-saturation keys for L = 1.4 s down to 1.0 s, plus the 3), **assuming h is about 0.2 s**, until
  those users log in (the rehash) or `user passwd` replaces their hashes. **The two `503`s stay uncharged on purpose**: charging them
  would let a server-side stall (a full queue, a slow host) charge honest users' peer keys. With current-parameter hashes saturating
  the queue costs 900 / (h / 2) = 9,000 verifications = 90 / h = 450 keys at h = 0.2 s (150 at 0.6 s, still above the formula's 94.7), so the formula governs there.
  **A holder of a valid account needs only 8 addresses:** a login with a **correct** password is never charged, and it holds its
  slot for the body read (up to 2 s, the client controls it) + the hash (0.2 s) + the insert, so about 2.2 s or more per login,
  repeated without limit (each success also creates a session, evicted at 8 per user, 3.5). That is a denial by an authenticated
  account, not by an outsider, and **the recovery is `wardenlens user disable <name>`** on the host (it deletes that user's
  sessions and the next snapshot refuses the account; there is no automatic bound). **Any LAN host that can claim
  many addresses (for example IPv4 aliases in its subnet, a /24 has 254) can still deny NEW browser logins to everybody**;
  existing sessions, bearer tokens and the host CLI are unaffected. This is stated as an accepted residual (Consequences, Owner
  action 6).
- **Docker bridge.** **Whether peers behind a Docker bridge share one key depends on how their traffic reaches the container, and
  this ADR does not assume a case; #329 must OBSERVE which one applies to the deployed compose, from an IPv4 and an IPv6 client, and
  record it in `docs/deploy.md`.** Docker's default iptables DNAT for a published IPv4 port keeps the LAN peer's own address, so
  peers then have their own keys. **Every LAN client arrives from the one bridge-gateway address** when the traffic is relayed
  instead: through `docker-proxy` (host-originated and loopback traffic, an IPv6 client of a bridge without IPv6, a setup with
  `iptables: false`), through rootless Docker's built-in port driver, or as a container's hairpin to a published port. That key is
  **non-loopback**, so it is **hard-limited** (20 failures per 15 minutes, the admission peek) and **allows one login request in
  flight**, for all those clients together: one LAN user's failed logins or one slow login refuses the others (`429` for up to 15
  minutes, `503` for a few seconds). It is why section 8.8 offers only (a) TLS or (b) `network_mode: host`, where the real peer
  address is seen; `api.trusted_proxies` must not list the bridge gateway (risk 9: only an authenticated proxy may replace the key).
- **One request per key.** One login in flight per peer key can block benign concurrent logins that share a key (a family on one
  IPv6 /64 logging in at the same moment: the second gets `503`, retries in 5 s); see trade-off (a) of 5.3.
- **Behind `tailscale serve` without `api.trusted_proxies`, every tailnet peer shares the one loopback key**, and the host's own
  browser shares it too (a loopback client), so one tailnet attacker running one login at a time can make **new** logins answer
  `503` for most of the time for everybody on that key, **the host browser included**. Existing sessions and bearer tokens are
  unaffected. **Recovery paths that do not depend on the browser login:** the CLI on the host (`wardenlens token create --role
  admin` for a bearer token, `wardenlens user passwd <name>` which also clears that name's counters but not the peer key, 5.3) and sessions already
  open. **ADR 0015 must configure `api.trusted_proxies` (risk 9) and is the named owner of that fix.**
- A real user can therefore be refused (`503` or `429`) during an attack; the design bounds the damage, it does not make the login
  un-deniable.

**5.2 API (core).** The policy is reserve then commit, so concurrent attempts cannot all pass a check made before any of them has
failed: `try_reserve(now, name_key, peer_key) -> Reservation | Refused { retry_after }` counts the attempt as **pending** in every
scope **before** the hash permit is requested; then exactly one of `commit_failure(r, now)` (the pending attempt becomes a
failure in the window), `commit_success(r)` (clears the **pair** and the **username-wide soft** counters of that name, **not** the hard ceiling count of
5.3) or `release(r)` (**only**
when verification never started: the queue was full or the 2 s wait timed out; and, **after a correct password, when the server itself failed** in the session insert (lock timeout or `SQLITE_BUSY`, see below). **A server-side failure is never a counted failure.** (`release` removes the reservation's pending count only. The unverified-login charge of 5.1 is separate and is recorded by the admission guard: a client that goes away while the job waits for units does not cancel the job, which resolves the reservation itself (Amendment #446); a server-side `503` is neither charged nor counted.) **Pending
attempts count toward every limit** exactly like failures.

**Cancellation (the verification owns its outcome).** Once the hash units are granted, the `OwnedSemaphorePermit` **and** the
`Reservation` (and the slot and per-key guards of 5.1) are **moved into the blocking job**. **The job's order is: verify; compute
the new hash if the stored parameters are old (section 2.4); release the hash permit; rehash write; insert the session conditionally (below); then `commit_success` if a row was
inserted and `commit_failure` for a wrong password or a conditional insert that inserted zero rows**, itself, whatever the client does (a dropped connection or a cancelled request future
cannot release the units early (the job releases them itself after its last hash), so no more than 2 hashes ever run at once, and cannot skip the record). If the client has gone,
the inserted session is an **orphan**: it never reaches a client, **counts toward the 8-per-user eviction** and is pruned at its
expiry (accepted).
**Guard ownership (one owner at a time, no overlap).** *Before the spawn* the request future owns the `LoginAdmission`
(armed: a drop charges, 5.1) and the `Reservation`, **which has its own drop-release** (the pending count is removed when it
is dropped unresolved) and is dropped **before** the admission, so a reset **before the spawn** (during the body, or during the user
read) releases the reservation first and the admission then charges exactly one peer failure. *At the spawn* the admission is disarmed and **all four guards (the slot,
the per-key guard, the hash permit and the reservation) move into the job and are held only by it**; the permit is released after the
job's last hash and before its store steps (2.4), the other three when the job ends, whatever the client or the request future
does. *After the spawn* the request future owns **no guard**: it holds only the
job's result channel and awaits it for at most **10 s from the grant of the hash units** (the wait for the units is the task's own,
at most 2 s, and has its own uncharged `503`, so it is **outside** the backstop; the job proper is bounded at 6.6 s with the
estimates above and at **L + h + 2 x 2.5 = 0.95 + 0.16 + 5 = 6.1 s** as measured in #292, so the backstop exceeds it by 3.9 s,
more than the required 3 s; it is a backstop for a starved blocking pool). When that deadline expires, or the client has gone, the future answers `503 unavailable`
(`Retry-After: 5`) or is dropped, **and the slot is not freed by it**: the job keeps the slot until it ends. A job that completes after the deadline leaves an orphan session if it inserted one (accepted, above). Tests
(#292): a request future dropped after the spawn leaves the slot held until the job ends (a ninth login gets `503` meanwhile); a
job stalled on a test latch past 10 s of virtual time gets the `503` answer while its slot is still held; **a reset during the user read (before the spawn) raises the peer count by exactly 1 and leaves nothing pending**; **a reset during the hash wait (inside the job) charges a wrong password once, a right password nothing, and a wait that times out nothing, and leaves nothing pending**; the hash permit is free again while the job waits on a held index lock.
A reservation that is neither committed nor released is released by a 30 s
expiry (a leaked task cannot hold a slot; the expiry **logs a warning**, because only a bug reaches it), and **a `commit_failure`
that arrives after that expiry still records the failure**. Failures are counted in memory in a sliding window of **15 minutes**.

**The session insert is conditional and runs inside the job.** The pair `(password_hash, password_changed_at_ms)` comes from the
**snapshot** of section 7, read by the request future before it asks for units, **with no store call** (the units are sized from that
snapshot hash before the spawn, 2.4). **Consequence, stated:** after `user passwd`, until the next refresh (normally under 2 s,
section 7; at most 300 s, because a snapshot older than that refuses the login with `503` before admission, 5.1) a login with the **new** password verifies against the old hash and fails, and one
with the **old** password verifies but the insert (which reads the database) inserts zero rows: both are `401` and counted. The
refresh's clear (5.3) removes the name's counters, but not the peer scope's. After a correct password (and the rehash, if any) it inserts the
session **in one transaction conditioned on `users.password_changed_at_ms` still being the value it read, and the user not being
disabled** (`INSERT ... SELECT ... WHERE EXISTS (SELECT 1 FROM users WHERE id = ? AND password_changed_at_ms = ? AND disabled =
0)`, together with the eviction of a ninth session of section 3.5, `prune_expired(now)` and the revoke of the presented session of 3.5: **all in the one insert transaction, and the eviction and the revoke are skipped when the insert affects zero rows**, never a separate store call of the job). **The condition is on `password_changed_at_ms`, not on
`password_hash`**, because a rehash rewrites the hash and does not bump the timestamp (5.3): a second device's concurrent
rehash after a parameter raise must not turn a correct password into `401` plus `commit_failure`. For the condition to mean
"the password was not changed", **`user passwd` sets `password_changed_at_ms = max(now_ms, old + 1)`** (strictly greater, so
a change in the same millisecond is still seen; #294) and `user disable` and `delete` change `disabled` or remove the row.
Zero rows inserted is the same `401`, and the attempt is counted with `commit_failure`. Without this a `user passwd` or `user
disable` that commits between the verification and the insert would be followed by a session that outlives the change.
**Narrowed claim:** a correct password is counted as a failure **only** when a real change raced the login, that is
`user passwd`, `user disable` or `user delete` committed between the verify and the insert (the typed password is then no
longer valid for that account); a server-side timeout, `SQLITE_BUSY`, a lost rehash race or a rehash failure **never** is.
**Rehash.** The rehash is `UPDATE ... SET password_hash = <new> WHERE id = ? AND password_hash = <the verified old value>`, so a
concurrent `passwd` is never overwritten. **It is best effort and never changes the answer** (this settles section 2.4 against
this section): zero rows updated (a second device already rehashed, or `passwd` ran), a lock timeout, `SQLITE_BUSY` or any
store error are **logged and ignored**, and the job **continues to the insert** against whatever hash is in place; the next
login retries the rehash.

**The timed lock (a helper in `wardenlens-cli`'s `SharedIndex`, used by every authentication store call).** The job holds the
shared `Mutex<Index>` while it writes, so each store step takes the lock with `lock_until` and never with a bare `lock()`:
- **Loop.** `try_lock`; on success return the guard; on `Poisoned` return `into_inner()` (a poisoned lock is still usable, because
  every index call is one statement or transaction: the same rule and the same code as `SharedIndex::lock`); on `WouldBlock`
  compare the clock with the deadline, return `LockTimeout` if the deadline is **reached (`now >= deadline`)**, otherwise sleep and retry.
- **Backoff:** 1 ms, doubling to a **cap of 10 ms** (1, 2, 4, 8, 10, 10, ... ms), and the last sleep is cut to the time left, so the
  loop never overshoots the deadline by a sleep. (`std` has no timed lock.)
- **Deadline: absolute, given by the caller, never computed by the helper** (amended by #418; built in `wiring/index/cell.rs`). The caller
  reads a **monotonic** clock (never the wall clock `now_ms` of the throttle, which can jump) when it asks for the store step, **before** it
  waits for a permit, and passes that time + 2 s (for a write `start + D - 0.5 s`, section 7 rule 1). It is not extended per iteration. A
  closure that starts late, behind a permit or a full pool, therefore gets what is left and never a fresh 2.5 s; at a deadline
  already past it does not run. Test: `a_late_closure_gets_no_fresh_lock_budget`.
- **Injected clock and sleeper:** the helper takes a `MonotonicClock { now() }` and a `Sleeper { sleep(d) }` (production:
  `Instant` and `thread::sleep`, running on the blocking pool), so the timeout branch is tested under TEST-5 without real waiting:
  with the lock held by the test and a fake clock that advances by each requested sleep, the helper returns `LockTimeout` after
  the exact sleep sequence above summing to 2 s, and the `503` branch follows.
- **What 2 s bounds: only the wait for the lock.** It does not bound the statement that follows; that is the busy timeout below.
- Tests (#292): the `LockTimeout` branch and the exact sleep sequence; a poisoned mutex is recovered through `into_inner` and the
  step proceeds; a lock released at 1.9 s of fake time is taken; **a clock exactly at the deadline (`now == deadline`) is `LockTimeout`, one tick before it is another try**; the deadline is not extended by retries.

**The store step bound: a short busy timeout on the auth write path.** Once the job holds the lock, a statement can still wait for
the **SQLite writer lock** held by a CLI process (`user passwd`, `token create`), up to the connection's `busy_timeout` (ADR 0005
section 5: 5000 ms). The auth write path therefore sets **`busy_timeout = 500 ms`** (a scoped setter on the index handle,
applied after the lock is taken and **restored to 5000 ms by a drop guard before the lock is released**, so no other caller of the
shared handle ever sees 500). **ADR 0005's 5000 ms stays the default; this is a back-reference line #291 records there, not a
change to ADR 0005.** Each step is **one transaction opened `BEGIN IMMEDIATE`**, so it waits for the writer lock **once**:
**one store step is at most 2 s (lock wait) + 0.5 s (busy timeout) = 2.5 s**, plus the disk time of the write itself, which is
not bounded here (as for every writer). **How a store error resolves:** **any** store error (busy, I/O, constraint, schema; typed, naming its cause, ERR-6) in the
**insert** step answers **`503 unavailable` (`Retry-After: 5`) and `release(r)`, never `commit_failure`** (nothing was written, the
password was correct; zero rows inserted is **not** an error, it is the `401` above); in the rehash step it is logged and ignored (above). A lock timeout in the insert step resolves the same
way. **A row that is written late (after the request future's 10 s answer) is an orphan** (accepted, as above).
Tests (#292): **after a parameter raise, a login whose hash is rehashed still gets its session**; **two devices after a parameter
raise**: both verify against the old hash, the first rehashes, the second's rehash updates zero rows and **both logins get a session,
no `401`, no `commit_failure`**; a `passwd` through a second handle between verify and insert gives `401`, no row and one
`commit_failure`; a rehash that fails (lock timeout, busy, a failing store seam) still ends in a `200` with a session, the old hash
unchanged; an insert that hits `SQLITE_BUSY` (a second connection holding the writer lock) gives `503` and **no** counted
failure, and the reservation is released; the busy timeout is 500 ms during the step and 5000 ms after it.

**5.3 Scopes and keys.**

| scope | limit per 15 min | kind | key |
|---|---|---|---|
| **(username, peer) pair** | **5** | hard | the trimmed, then lowercased submitted name truncated to 64 bytes (whether or not the user exists, so a `429` is not an existence oracle) and the **full canonical address** of the peer |
| **username-wide** | **20 soft; 100 hard ceiling** | soft, then hard | the name alone |
| **peer** | **20** | hard (soft for loopback) | IPv4: the full address; **IPv6: the /64, for every peer, local or remote, except peers inside the Tailscale IPv6 prefix, which are keyed on the full address**; loopback is one key and is soft. Every admitted login that ends without a verification (a 408, a late 400, a reset, a post-body 429) records one failure here, peer scope only (5.1) |
| **all logins** | **60** | soft | one global bucket |

**Tailnet exception.** A peer whose canonical address is inside the Tailscale IPv6 prefix (named by reference to ADR 0015 and
Tailscale's documentation, never written here) is keyed on its **full address**: the coordination server assigns tailnet
addresses, a node cannot rotate through them, and a /64 key would collapse the whole tailnet into one bucket. **ADR 0015 owns and
must verify that assignment property.** (A tailnet IPv4 address is already a full-address key.) A #290 case covers it.

The throttle **no longer uses the ADR 0008 section 8 class** (`live.local_networks`): that list does not contain a household's
global-unicast prefix, and a per-address key would let one host rotate its addresses for unlimited buckets. The canonical address
is `to_canonical` (an IPv4-mapped address is its IPv4 form); the scope id is ignored; the address is the one resolved by the
forwarding rules of ADR 0008 section 8 (the TCP peer unless it is in `api.trusted_proxies`).

- **Hard** means over the limit is refused. **Soft** means: the request is refused **exactly when the scope is over its limit AND
  the request's own (username, peer) pair has a failure or a pending attempt in the window**; the test is always the pair, never
  the name or the overflowing scope's own key (those always have failures once they overflow, which would make every soft bucket
  hard). A request whose pair is clean is still verified, under the admission of 5.1 and the permits of section 2.4. A hard
  scope refuses whenever it is at its limit.
- **`Retry-After`:** a hard refusal says when the refusing scope drops below its limit (the oldest counted failure leaves the
  window); a soft refusal says the **minimum** of the pair's newest failure ageing out and the scope dropping to its limit;
  minimum 1 s, maximum 900 s; a pending-only count says 5.
- A **successful** login clears the **pair** and the **username-wide soft** counters of that name; it does **not** clear the
  **hard ceiling count** (a separate counter of every failure of the name) and not the peer or global ones.
- **A change of the user's row clears the name's counters** (not built yet; #878 does it for both forms, ADR 0020 section 2). When the cache refresh (section 7) loads a new snapshot it **diffs it with the old one per user id**, and clears that name's pair,
  username-wide and ceiling counters in the throttle **only when `password_changed_at_ms`, `disabled` or `role` changed** (`user
  passwd`, `user disable`, `user role`; `user enable` comes with ADR 0020). **A rehash must not bump
  `password_changed_at_ms`** and a preferences `PUT` changes none of the three, so neither clears anything. The clear removes the
  failure timestamps and **keeps the pending counts** of attempts in flight (it is part of the proptest model of 5.3). So
  `wardenlens user passwd <name>` really recovers a locked name. **The attacker can lock it again** by causing 100 failures; this
  is stated, not prevented. Tests (#290/#292): lock a name at 100, change the row through a second handle, and the next login for
  that name is verified; **a preferences `PUT` and a rehash leave the ceiling count untouched**; a clear while an attempt is pending
  keeps the pending count.
- **Bounds this gives, with the numbers.**
  - From **one /64 or one IPv4 address**: at most 20 failures per 15 minutes (the hard peer bucket), so address rotation inside
    the same /64 buys nothing.
  - **Per username, from every address together**: soft limit 20 and a **hard ceiling of 100 failures per 15 minutes**, which a
    success does not reset, i.e. online guessing is bounded at **about 9,600 guesses per day per username** (100 x 96 windows),
    whatever addresses the attacker uses. **Caveats:** the figure assumes the ceiling map is not evicted (more than 4096 distinct
    names inside a window evicts it; the cost is in the eviction bullet) and that nobody runs `user passwd` or restarts the service
    (each clears the counters).
  - **Per username from one address**: 5 per 15 minutes.
  - The soft scopes (username-wide above 20, loopback peer, global) never lock out a request whose pair is clean.
- **Accepted trade-offs (also in Consequences and risk 5).** (a) A compromised device inside the household's own /64 can lock
  IPv6 logins from that /64 for 15 minutes at a time (renewable); existing sessions, bearer tokens, IPv4 and loopback still work and
  the attacker is already on the LAN. (a') One login in flight per peer key can block benign concurrent logins from one household /64 (the second gets a `503` and
  retries in 5 s). (b) An attacker who can cause 100 failures per 15 minutes for a username **locks that
  username out**, the real user included; sessions, tokens and other usernames keep working, and the owner recovers with
  `wardenlens user passwd <name>` on the host (which clears **that name's** counters, above, **not a filled peer key**) or a restart; the attacker can lock it again.
  **A browser login on the host is not a recovery path** (it shares the loopback key and the rest of the throttle). (b') Any LAN
  host with many addresses can deny new browser logins to everybody (5.1); **an account holder needs only 8 addresses** (correct logins are never charged; recovery `wardenlens user disable <name>`). (b'') **A peer key that fills its 20 failures gets no new browser login for any username for up to 15 minutes.** Because the unverified-login charge also counts a user's **own** refused retries (a `429` from the pair scope after the body is charged to the peer key, 5.1), a person who mistypes 5 times and retries 15 more times fills their own peer key: from then on **every username** is refused at admission from that key (`429`, the oldest failure ageing out gives the `Retry-After`), **everyone sharing the key included** (an IPv6 /64, a Docker bridge-gateway key). **The loopback key is soft and never peeked**, so behind `tailscale serve` a full loopback key refuses only requests whose pair is dirty (5.3), not every username. **`wardenlens user passwd <name>` clears the name's counters and does not clear a peer key**; recovery is **at most 15 minutes, or a service restart** (the throttle is in memory). The charge is kept because without it the post-body pair `429` would hold slots for free (scenario B of #404). A CLI peer-unlock would need a channel into the running process and is **not built**; it is a possible future ticket (open risks). (c) During an attack that overflows a soft
  scope, a real user who has already mistyped once in the window is refused on the retry until it ages out.
- Memory is bounded: at most 4096 keys per map (pair, username, peer), each holding at most its limit of timestamps plus its
  pending count. When a map is full the entry evicted is chosen **among keys with nothing pending, the one whose newest failure
  is oldest**. **Amplification, stated:** evicting a pair or peer key resets its counters, so to reset older keys' budgets an
  attacker must first create more than 4096 distinct keys with verified failures inside one window. That costs 4096 hashes (about
  7 minutes of all the login capacity at 0.2 s over two units) **and** needs at least 205 distinct IPv4 addresses or /64 prefixes
  (the hard peer bucket allows each only 20 failures per window), or the loopback key, which allows one login request in flight at a time;
  the per-username hard ceiling of 100 is a separate map keyed by name and is not reset by pair or peer eviction (a flood of more
  than 4096 distinct names can evict it too; the bound is then the cost above).
- The state is not persisted: a restart clears it (accepted; the attacker needs a restart of the service).
- **Tests.**
  - (#290) A proptest whose model **includes in-flight attempts** (random interleavings of reserve, commit, release and time over
    users, IPv4, IPv6 and mapped peers). **Invariant (a):** for reservations resolved before expiry, no hard scope ever has more
    admitted failures plus pending attempts than its limit in any 15-minute window; **the overshoot equals exactly the number of
    reservations that expired and were then committed**, and the test asserts that equality. **The model includes the clear** of a name's counters on a user-row change (timestamps removed, pending kept). **Invariant (b):** a soft scope
    refuses exactly when it is over its limit and the request's pair is dirty (and the `Retry-After` is the minimum of the two
    clocks).
  - **Named cases (#290):** a loopback peer over 20 with a fresh pair is still verified; a username-wide count over 20 (below 100)
    with a fresh peer is still verified; 20 failures behind a collapsed loopback peer still let a clean pair through; **a username
    at 100 failures refuses every pair**; a LAN peer with a **global-unicast IPv6 address under the default config** (no
    `live.local_networks` entry) shares its /64 bucket with another LAN host, and **address rotation inside one /64 is bounded at 20**;
    two IPv4 addresses have separate buckets; a leaked reservation's late `commit_failure` still records and logs; **a peer inside the Tailscale IPv6 prefix is keyed on its full address** (two tailnet peers
    never share a bucket) while two other addresses of one /64 do; **`commit_success` does not reduce the hard ceiling count**; a
    408 records one failure in the peer scope only; **`record_peer_failure(now, peer_key)` adds one failure to the peer scope and to no other (pair, username, global), for a loopback key too (soft)**, and is part of the proptest model; a boundary test at the exact millisecond a failure ages out.
  - (#292) **Wiring tests:** concurrent wrong-password logins for one name from many peers run at most 5 verifications per pair
    (counted through the seam) and the rest are `429`; **N logins whose clients disconnect after the hash has started** still give
    at most 5 counted verifications, **at most 2 hashing at once** and each a recorded failure; **a second concurrent attempt from
    the same peer key is an immediate `503`** with no hash; **9 simultaneous logins from 9 distinct peers** (8 slots) answer the ninth at once with `503`;
    **64 slow-body logins from distinct peers** (a head, then nothing) are freed by the 2 s body deadline, each records one
    failure in its peer scope, and **an authenticated `GET` completes meanwhile**; **the unverified-login charge, one IPv4 address and 21 sequential attempts in each of three cases: (1) near-2 s `400` bodies** (the body `{"username":"x","password":"y","z":0}`, last byte at 1.95 s of virtual time, an unknown key, so `400`); **(2) post-body pair `429`s** (attempts 1 to 5 are wrong passwords for `x`, which fill the pair (x, address); attempts 6 to 20 are slow bodies for `x`, each answered `429` by `try_reserve` after the body); **(3) mid-body resets** (a head, part of the body, then an RST at 1.95 s). **In each case the peer count rises by exactly one per attempt (20 after 20; this kills a double charge and a missing charge), the 21st attempt is `429` at admission before its body is read with no slot held, and another address is still admitted.** Further cases: a server-side `503` (queue full, hash-unit wait timed out) charges nothing; a correct password charges nothing; `403 origin_not_allowed`, `415`, `insecure_transport` and a `Content-Length` over 4096 (`413`) or missing (`400`) are refused **before admission**, hold no slot and charge nothing; the charge is recorded **before** the per-key guard is released (the next request from that key sees it); the admission peek's own `429` charges nothing; **8 slow bodies from one IPv4 address: 7 get an
    immediate `503` and a different address is still admitted**; **after 20 slow-body `408`s from one IPv4 address in the window,
    the 21st request from it is refused with `429` before its body is read (no slot held), and another address is still admitted**
    (and a body that would complete at about 1.9 s is refused the same way once the key is at its limit); the per-key in-flight counter is released with the slot and is
    distinct from the throttle's pending count; a queue of 2 hashing + 4 waiting answers the next login with an immediate `503`; **race test:** `passwd` and
    `disable` through a second handle committed between the verification and the insert make the login `401` and leave **no session
    row** (and the 8-session eviction is not applied).
  - (#293) The `Public` match precedes authentication: a login carrying an expired, revoked or malformed cookie is processed (no
    `401`, nothing cleared); the 8-slot admission is taken before the body read.
- The log line for a failure carries the peer and the **first 8 hex digits of `HMAC-SHA256(random per-start key, trimmed,
  then lowercased name)`** (a random key, so the digest cannot be reversed by a dictionary of names, and a name typed as a password stays secret),
  never the name or the password; sampled one in 64 as the token failures are.

> Amended by ADR 0015 (#372): a connection on the proxy listener has its own soft peer key, and the full-address key applies only to direct tailnet sources on a tailnet-bound listener (ADR 0015 section 4).

### 6. One authentication layer and one route table (SEC-10)

**6.1 Order of checks** for every request (a refusal never holds a permit and never reaches the handler):

0. **Public routes are matched first**: if the (method, path) is a `Public` row (health, login) the request skips authentication and
   ignores every credential header (section 3.5); the login route then runs the **pre-admission head checks** of section 5.1
   (`Origin`, `insecure_transport`, `Content-Type`, `Content-Length`, and a too-stale snapshot's `503`; each refusal holds no slot and charges nothing) and takes its admission (section 5.1) **before reading the body**: the 8 slots, the per-key in-flight guard, then the
**peek of the non-loopback hard peer bucket (`429 too_many_attempts` when it is at its limit)**; from then on an admitted login that ends without reaching password verification is **charged one peer-scope failure** by the admission's drop guard (5.1);
1. header shape: `Authorization` at most 128 bytes, `Cookie` fields at most 4096 bytes in total (section 3.3);
2. **authenticate** from the in-memory snapshot (section 7): a bearer token (ADR 0004 verification, with the dummy-digest path) or
   the session cookie; `401 unauthorized` on none, bad, expired, revoked or disabled;
3. **route and role** from the route table (section 6.2), the row being the one of the path pattern the router matched: a path
   under `/api/` the router did not match is `404`; a matched path that has rows for other methods but not this one is
   `405 method_not_allowed` with the table's `Allow`, answered by the layer and never forwarded; `403 forbidden` when the role is
   too low, when a matched path has no row at all (never "viewer by default") or when a session-only route is reached with a
   bearer token; and a media row whose `head`
   cell is `405` answers `405` to `HEAD` here, **before any permit** (ADR 0008 section 4);
4. the **transport class** of ADR 0008 section 8, on the routes whose table row says so (HTTP live): `403 transport_not_allowed`;
5. for a cookie: `Sec-Fetch-Site`, `Origin`, then the CSRF header (section 4); for a bearer: `Origin` when present;
6. the handler, which takes the per-principal and global caps last (ADR 0007 section 9, ADR 0008 sections 6 and 7).

Amendment #293: a path on which **every** row is `Public` (the health) answers a method it does not list with `405` and `Allow`
without a credential, since refusing it reveals nothing; on any path with a non-public row the `401` comes first. A bearer caller's
`Origin` check (step 5) is skipped when the router was built without a session configuration, because there is then no allowed-origin
set to compare with. The same holds in the `503` stand-in mode (a damaged CSRF key): the service then has no session
configuration, so a bearer request is not checked against an origin set; a bearer client is not a browser with ambient credentials.
The row for a request is the one of the path pattern the router matched, a matched path without any row is `403`, and a request the
router did not match is `401` before authentication and `404` after it, never forwarded. Only the layer's own `405` carries `Allow`.

This is ADR 0008 section 6 rule 4 with the role check added after authentication. A path that matches no route is
authenticated first and then `404` (ADR 0004 and ADR 0010 section 5: unknown `/api/` path is `401` without a credential and
`404` with one; the same holds for `405`: a credential is required before the method is judged); non-`/api/` paths are the UI's public assets (ADR 0010).

**6.2 The route table** is one `const` slice in `wardenlens-api` and the only place a route's access is stated. One row:
`{ method, path pattern (the axum matched path), access, csrf, head, transport_class }`.

| `access` | meaning |
|---|---|
| `Public` | no credential (health, login) |
| `Viewer` | any authenticated principal, session or token (admin included) |
| `Admin` | role `admin`, session or token |
| `SessionViewer` | a session of any role; a bearer token gets `403` (own preferences, own logout) |

What a bearer token may reach is no longer its role: each row also names the permission a key needs and how cameras are filtered (ADR 0020 section 6, with all routes).

> Amended by ADR 0022 (#948): one more value, `Control`: role `admin`, or a user with the right `control_cameras` (ADR 0022 section 4, with the controls it covers).

`csrf` is `Always` (unsafe methods and the ADR 0008 media GETs) or `Never`. `head` is `inherit` or `405`: **a `HEAD` inherits the
row of the `GET` of the same path (same access, same `csrf` rule)** except the ADR 0008 section 4 media rows (`live`, `live/ws`,
`clip`, `recap`), which say `405` so that a framework mapping `HEAD` to the `GET` handler can never open a stream or take a
permit. Initial content:

| route | access | csrf | note |
|---|---|---|---|
| `GET /api/v1/health` | Public | Never | the body is ADR 0004's, ADR 0010's `ui` and ADR 0014's `mode` (section 6.5) |
| `POST /api/v1/session` | Public | Never | login: Origin required, throttled, `Content-Type: application/json`, body at most 4 KiB, schema `{"username":"<string>","password":"<string>"}` and **no other key** (an unknown or missing key is `400 bad_request`, so no extra field is ever interpreted) |
| `GET /api/v1/session` | SessionViewer | Never | bootstrap (section 6.4) |
| `DELETE /api/v1/session` | SessionViewer | Always | logout |
| `GET`/`PUT /api/v1/me/preferences` | SessionViewer | GET never, PUT always | |
| `GET /api/v1/openapi.json`, `/cameras`, `/recordings`, `/storage`, `/events`, `/events/ws` | Viewer | Never | `events/ws`: cookie upgrades need `Origin` |
| `GET /api/v1/recordings/{id}/file`, the `live` routes, `live/capabilities`, `clip`, `recap`, `live/ws` | Viewer | Always (HTTP) / Origin (`live/ws`) | ADR 0008 sections 6 and 8; `live` HTTP rows set `transport_class` |
| camera-change and vendor-account routes (ADR 0012) | Admin | Always | owned by ADR 0012's tasks; they add rows, never bypass the table |

Tests (#293): a loop over **every route of the router** (the OpenAPI paths plus the non-documented upgrade routes) asserts it has
a row and every row has a route; unauthenticated is `401` except `Public`; a viewer is `403` on `Admin`; an admin passes; **a
`HEAD` on every row gives its `GET` row's verdict (and `405`, with no permit taken, on the four media rows); every known path
with an unlisted method gives `405` with `Allow`; an unknown `/api/` path gives `404` after authentication and `401` before it.**
A matched route without a row fails the test and answers `403` at run time. **Mutation checks** recorded in the PR (TEST-8): removing the role
lookup, the `Origin` check, the CSRF compare or the cookie-or-bearer exclusivity each fails a named test.

**6.3 Errors.** All bodies are `{"error":"<code>"}` and nothing else (the existing coarse mapping gains distinct codes):

| status | code | when | extra |
|---|---|---|---|
| 400 | `bad_request` | malformed body, wrong `Content-Type` shape, a login `Content-Length` missing or not a number (before admission) | |
| 401 | `unauthorized` | no, bad, expired, revoked or disabled credential; every login failure | `WWW-Authenticate: Bearer`; never clears the cookie (ADR 0020 section 2) |
| 403 | `forbidden` | role too low; matched path with no table row at all; session-only route with a token | |
| 404 | `not_found` | path under `/api/` the router did not match, after authentication | |
| 405 | `method_not_allowed` | matched path with rows for other methods, this one unlisted; `HEAD` on the four media rows (before any permit) | `Allow` (the table's methods; only this answer carries it) |
| 403 | `origin_not_allowed` | `Origin` not in the set, `null`, malformed, duplicated, or required and absent | |
| 403 | `csrf_failed` | CSRF header missing or wrong; `Sec-Fetch-Site` `same-site` or `cross-site` | |
| 403 | `insecure_transport` | login on a plain connection from a non-loopback peer | |
| 413 | `payload_too_large` | login body over 4 KiB (a declared `Content-Length` over 4096 is refused before admission; the read limit is the second line) | |
| 415 | `unsupported_media_type` | login without `Content-Type: application/json` | |
| 429 | `too_many_attempts` | throttle (section 5); **also the admission peek of 5.1** (the peer key is at its hard limit, answered before the body is read); a `try_reserve` refusal after the body (charged by the admission guard, 5.1) | `Retry-After` |
| 408 | `request_timeout` | login body not complete within 2 s of the head | |
| 503 | `unavailable` | a store call or the auth step exceeded its timeout (a write: lock wait 2 s plus 0.5 s busy timeout; a lookup or an upgrade: 2 s, section 7) or hit `SQLITE_BUSY` (section 5.2: released, never counted); the snapshot is older than 300 s (**a login gets it before admission, or after the body when the snapshot ages out meanwhile (5.1); uncharged both times**); **a login refused by admission**: no login slot (8), a login request is already in flight for the peer key, the hash queue (2 running + 4 waiting) is full, or no hash units within 2 s | `Retry-After: 5` |

**6.4 Session bootstrap.** `POST /api/v1/session` (login, `200` plus the cookie) and `GET /api/v1/session` return the same body:

```json
{"user":{"name":"alice","role":"admin"},
 "csrf_token":"<43 characters>",
 "environment":"production",
 "ui_bundle":"0123456789abcdef",
 "idle_expires_at_ms":1764453200000,
 "absolute_expires_at_ms":1764996400000}
```

> Amended by ADR 0022 (#948): `user` also has `control_cameras`, true if the user may control cameras (ADR 0022 section 4).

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
behind `RwLock<Arc<AuthSnapshot>>` (the lock is held only to clone the `Arc`). **The authentication verdict never touches the index** (the logout delete and the preferences `PUT` are writes under the permits of section 7 rule 1, not part of the verdict): the verdict
is a pure function of the snapshot, the request and `now` (core; the lookup logic, the expiry rule and the principal key are
pure). Unknown ids in a fresh snapshot are `401` without a store call.

- **Refresh path, independent of the event writer.** A refresher task loads the snapshot through a **read-only reader** (WAL
  readers do not wait for the writer): it polls the single row `auth_generation.n` every **1 s** in a read transaction and reloads when it
  changed, and reloads anyway every 30 s. (`PRAGMA data_version` is **not** used: it is file-wide, so every recorder commit and
  every `last_seen` touch would trigger a reload. The generation row is bumped by triggers on `users`, `sessions` and
  `api_tokens` only for changes that matter to authentication, section 2.7. **On `users` it fires on every update, a preferences `PUT`
  included, and stays so (decided in #418):** the poll joins all changes of one second into one reload, so a client that saves
  preferences in a loop costs at most one reload per second. **With #878 (ADR 0020 section 2) each move also wakes every
  re-validation**, at most once a second: up to 128 open streams then look up their credential every second, in form A through the 16
  permits. That is accepted with it: an early look that fails is not a failed period. A list of columns would fail open: the first new column that matters and is
  forgotten in it, such as `must_change_password` of ADR 0020, would be a change that no snapshot sees. Test:
  `the_auth_generation_moves_on_every_change_that_matters_and_on_nothing_else`.) The rows and the generation they belong to are
  read in **one** read transaction, so a snapshot carries the generation it reflects. The reader is a second read-only handle of the index crate (task #291 adds it; **ADR 0005 section 5's same-process
  registry must allow it**, an amendment that task records). **Fallback if that is refused:** the same refresher goes through the
  shared lock, off the request path. The benefit then is smaller but real: requests still never wait on the lock, and a stalled
  index only ages the snapshot (below).
- **Invalidation rules.**
  1. A change made by the **CLI** (`token revoke`, `user disable`, `user passwd`, `user role`, `token create`, `user add`) becomes
     visible within the poll interval plus one reload, **normally under 2 s**. A newly created token or user can therefore
     answer `401` for up to that long (documented in `docs/deploy.md`).
  2. A change made **by the API itself** (login adds a session, logout removes one) is written to the index with a **2.5 s timeout** (2 s timed lock wait + the 0.5 s busy timeout of 5.2)
     and then applied to the snapshot at once (write-through), so the acting client sees it immediately; a timeout answers `503`.
     **Write-through race:** a refresh whose read transaction began before the write committed must not erase it. The write
     returns the `auth_generation` value `g` it produced (read in the same transaction); the snapshot keeps each write-through
     change as an overlay tagged `g` and **re-applies every overlay with `g` greater than the generation of a newly loaded
     snapshot** on top of it, dropping an overlay only when a load with generation at least `g` has arrived. Test: a refresh
     that read before a login's write must still contain that login's session. The `last_seen` advance of a session is kept in the
     same overlay as a **max-merge** (`max(loaded, overlay)`), applied **only to sessions present in the newly loaded snapshot** (a
     session the load removed stays removed; a refresh that read before the in-memory advance must not move it back), so idle expiry is never shortened by a
     reload; the persisted copy lags by at most the 60 s flusher interval plus one flush duration (at most about 55 s at the caps, section 7 rule 2) plus one 30 s forced reload, so **after a restart a session
     may expire up to about 90 s early plus one flush duration, 145 s at the very worst**, never late (if no flush failed: a failed one waits for the next).
  3. Expiry is evaluated at request time from the stored millisecond timestamps, never from a timer.
  4. **Staleness.** A snapshot not refreshed for **60 s** is *stale*: requests are still answered from it (a store outage must not
     log everybody out), the age is exported in the health error list of ADR 0007's pattern and logged; at **300 s** it is *too
     stale* and every authenticated request answers `503 unavailable`, **and so does every login, before admission (uncharged, 5.1)**, (never `401`, so the UI shows "server busy", not a login
     prompt). A stale snapshot never resurrects an entry a later load removed. **Stated bounds:** if the refresher stalls (the
     store is wedged, or the fallback below blocks on the shared lock), a **revocation takes effect for new requests within 300 s**
     (until the snapshot is too stale and everything answers `503`), and **for an open socket within up to 390 s**: the snapshot
     is stale at 60 s and too stale at 300 s, the socket's re-validations from then on are *errors* (not negatives), and the
     third consecutive failed 30 s period (90 s later) closes it with `1011`. **The W1 timeline** (ADR 0007's wedged-index
     scenario) is therefore: t=0 the store wedges; t=60 s the snapshot is stale (logged, health error); t=300 s too stale, new
     requests `503`, sockets' re-validations start failing; t<=390 s a socket whose credential was revoked in the meantime closes
     with `1011` (not `4401`; a socket whose credential is fine closes the same way and reconnects with backoff). ADR 0007 W1
     and ADR 0008 section 6 assume 30 s and are **amended by this statement**; the amendment note is forwarded to #390. A healthy
     refresher gives the 2 s bound above.
  5. The ADR 0007 section 9 / ADR 0008 section 6 **30 s re-validation** reads the snapshot: *definite negative* (token revoked,
     session ended or expired, user disabled) closes with 4401; a too-stale snapshot or a failed read is an *error*, not a
     negative, and counts toward the 3 failed periods (1011).
- **Timeouts (two figures, not one).** **A write step on the authentication path** (the login's rehash and insert, the logout
  delete, the preferences `PUT`, the flusher's batch) has a **2.5 s** budget made of the **2 s timed lock wait** (the helper of 5.2, injected clock) and the
  **0.5 s `busy_timeout` of the auth write path** (ADR 0005 section 5's 5000 ms is left only to background callers that take the bare lock and to the command line: every
  request-path read and write has 0.5 s, rule 4 and amendment #420; #291 records the back-reference line there). **A credential lookup and the authentication step of a WebSocket upgrade have the 2 s deadline** that
  ADR 0007 section 9 cites ("Timeouts"): they read the snapshot and need no store step. A timeout answers `503 unavailable` with
  `Retry-After: 5` (a `SQLITE_BUSY` is the same `503`, never a counted failure). The rehash is best effort and answers nothing (5.2).
  A wedged cache or lock answers `503` before an upgrade, never a hung connection, and holds no permit (the order of ADR 0007
  section 9).
- **Blocking-thread bound (the "form B" of #397: a request future that times out or is dropped abandons a `spawn_blocking`
  closure, which runs on to its own deadline).** A dropped request frees its ConcurrencyLimit slot at once but not its closure, so the
  bound cannot be "64 + 1". It is made by permits, **rules 1 to 3 for the authentication path and rule 4 for every other route**:
  1. **Every store closure the authenticated request path starts outside the login jobs takes one of ADR 0007 section 9's 16 lookup
     permits.** The writers, all named: **the logout delete** and **the preferences `PUT`**, which **rule 1 owns** (each with the write deadline **D = 2.5 s from
     the start**, where *start* is the moment the handler asks for the store step, before the permit wait; the body and the authentication before it have their own bounds). `GET /api/v1/me/preferences` reads
     `users.preferences` from the **index** (the snapshot does not carry it), so it is a rule 4 route. The permit is taken as `timeout(D - 0.5 s, acquire_owned())` **inside the request's own deadline**, **moved into the
     closure and released when the closure returns**, never when the future times out or is dropped. **The closure's timed-lock
     deadline is `start + D - 0.5 s` (that is, start + 2 s), plus the 0.5 s busy timeout**, so a permit wait that has used the
     time leaves the closure a lock wait already past (`LockTimeout`, `503` at once) and it never outlives D except for the disk
     time of the write. These writes and the form-A lookups share the same 16. **Not request writes, and therefore not here:** the
     login-time revoke of a presented session (folded into the login's insert transaction, 3.5, 5.2), rehash and insert (the login
     jobs), `prune_expired` (a step of the flusher), `last_seen` and the bearer token's `last_used_at_ms` (the flusher, rule 2).
  2. **ONE background flusher task persists `last_seen` and `last_used_at_ms`; no request spawns a closure for either, and no request
     ever calls `touch_last_used`** (ADR 0004 section 9's "at most once per minute per token" is now met in memory, and the write is
     the flusher's; ADR 0004 carries a back-reference line). A request marks its session or token **dirty in memory, and only after authentication succeeded** (a wrong secret never keeps a
     token's `last_used_at_ms` current); a bearer token is marked at most once per minute by an **in-memory per-token gate**, which
     needs no store call; the gate map is bounded by the token cap and **pruned with the snapshot**. The flusher runs every **60 s**,
     **keeps at most one closure in flight** (chunks of 500 rows inside it, **not measured: the task that builds the flusher measures and restates the size** (ADR 0007 uses 250 and 256), each taking the timed lock afresh, each a 2.5 s write
     step), and also runs `prune_expired(now)` once an hour in that same closure, after the chunks. **One flush is therefore at most 22 chunks
     (2 for 512 sessions, 20 for 10,000 tokens) x 2.5 s = 55 s** plus the disk time of the writes, and 57.5 s in the hourly run (amended by
     #418): under the 60 s interval. A smaller measured chunk raises this, and that task restates it. Its statements are, for sessions **the statement of ADR 0020 section 1**, which
     moves `last_seen_ms` and `expires_at_ms` together and never revives an ended row, and for tokens, whose `last_used_at_ms` is **nullable** (ADR 0005) and where a scalar
     `max(NULL, x)` is `NULL` and would never write a never-used token, the **NULL-safe form keyed by the token `id`**:
     **`UPDATE api_tokens SET last_used_at_ms = CASE WHEN last_used_at_ms IS NULL OR last_used_at_ms < ?2 THEN ?2 ELSE last_used_at_ms
     END WHERE id = ?1`**; **never an upsert**, so a session deleted meanwhile (logout, `user passwd`, `user disable`, `user delete`)
     is not resurrected (the update matches zero rows). A **revoked token stays a row** (revoke is `UPDATE ... revoked = 1`; when rows
     are deleted: ADR 0020 section 6) and the flusher writes only `last_used_at_ms`, never `revoked`. **An id leaves the dirty set when its session or token
     leaves the snapshot.** A failed or timed-out flush leaves the ids dirty for the next run. **The dirty set is bounded at 512
     sessions + 10,000 tokens** (the caps of the snapshot, below).
  3. **The bound on the request-path index closures and the authentication closures: 16 (the permits: auth writes, and form-A lookups) + 8 (login jobs) + 1
     (the snapshot refresher: it awaits its reload with no timeout and has at most one closure in flight) + 1 (the flusher, which
     carries `prune_expired`) = 26 blocking threads** in form B. The 8 login jobs are all there can ever be, **including jobs past
     their 10 s backstop**, because a job holds its login slot until it ends and there are only 8 slots (5.2). **Which bound applies
     to which form:** in **form A** (the credential lookup is a blocking `TokenStore` call, today) ADR 0007 section 9's bound applies
     to the lookups and the writes together: **at most 16** (ADR 0007 section 9, amendment #490: re-validations take the authenticated share of the 16 permits, so the long-lived responses add no term),
     with the 8 login jobs and the flusher on top; in **form B** (the snapshot, this section) lookups are snapshot reads with no
     closure and the 16 permits cover the request-path writes (and, with rule 4, every request-path index closure), so the figure is 26. **Not counted in the 26:** the other blocking users of the process. **Downloads and clips** (amended by #418): each holds at
     most one blocking thread, so at most `api.max_downloads` (8) + `clip.max_concurrent` (4) of ADR 0008 section 7; the slot moves into the blocking
     open, so a client that hangs up frees no slot early, and the segment row that `open_segment` reads there is a rule 4 closure on that same
     thread (amendment #420 below). The recorders and the storage tick have their bounds in their ADRs; the store calls of ADR 0007's event writer take the 16 permits too.
  4. **Every index closure a request starts on any other route takes the same 16 permits plus the timed lock and answers `503` at its
     deadline. Built by #410 and #420** (`wiring/index/cell.rs`: the mutex is private to it, so request code cannot take a bare
     `lock()`). **A read** has the 2 s of the lookups. **A write on any route** (a user, a camera change of ADR 0012) has the figures of rule 1 for
     each store step (amended by #418): 2 s for permit and lock, the 0.5 s busy timeout, one transaction. Without the
     busy timeout a write behind a CLI command would wait ADR 0005's 5 s for the writer lock with the shared lock held, and the 2 s of
     every other caller would pass meanwhile. A route with more than one step, such as a camera
     change, gives each step its own start and holds neither permit nor lock while it waits for a camera; a step that times out
     before the camera was written ends the change without a write; after that the step that ends the change is tried again until it is stored, each
     try with its own start and at most 30 s apart. Only a permanent error or the end of the service leaves it for the next start (ADR 0012
     section 9.3). **Only with rule 4 is 26 the bound for the request-path index closures whatever
     the route.** The case that made it necessary: any holder of one credential could loop request-then-close on an index route, every
     request left a closure queued on the `Mutex<Index>` (a prototype passed 512 at 200 requests per second with a 20 ms lock hold), and the
     full blocking pool stopped the authentication path too. What remains is open risk 11. Tests: `writes_take_the_same_sixteen_permits`,
     `a_write_runs_under_the_half_second_busy_timeout_and_restores_it`.
  5. **Instrumented count, not the thread count:** a counter incremented when an auth-write closure starts and decremented when it
     returns (the idiom of ADR 0007 W1, whose counter includes these closures and the route closures of rule 4).
- **Tests (#293, #291):** a revocation through a second handle is `401` within 2 s of virtual time; with the index lock held by
  the test, requests are still answered from the snapshot; a snapshot made too stale answers `503`, **a login included, before
  admission (no slot, no charge)**; a store call over its timeout answers `503`; a removed entry stays removed after a stale snapshot
  is swapped back in. **Cancelled-request test (#293):** with the index lock held by the test and a fake clock, **N = 300 connections each send a logout
  or a preferences `PUT` and are closed at once** (the request futures are dropped, so their 64-slot permits are free again); assert
  the **instrumented count of outstanding auth-write closures is at most 16 throughout and 0 after the lock is released and the clock
  passes the deadlines**, that **`GET`s answered from the snapshot during the wedge return `200`** (`GET /api/v1/session` with a
  cookie, and `GET /api/v1/openapi.json` with a bearer token, which touches `last_used_at_ms` **in memory only**: the counter stays at
  0 for them), and that **the flusher has at most 1 closure outstanding** (the dirty sessions and tokens are kept and flushed after the
  release). A second case cancels right after the spawn at a rate above 64 per 2.5 s. **Flusher test:** a session logged out, then a
  flush: the row stays absent (the `max()` update, no upsert), and the id has left the dirty set; **a revoked token stays in the snapshot, is flushed, and stays revoked (`revoked = 1` unchanged); a token whose `last_used_at_ms` is NULL is used once, flushed, and the column is then non-NULL (the `CASE` form), and a second use inside the minute is gated in memory; a request with a wrong secret marks nothing dirty.** **Rule 4
  (#410):** the same loop against a route that reads the index (the segment listing) keeps the count at most 16
  (`three_hundred_closed_connections_on_the_recordings_route_leave_at_most_16_closures`).

> **Amendment #420 (marked; it restates no figure above).** (1) **Request-path reads also run under the scoped 0.5 s `busy_timeout`**, restored before the lock is released, so a statement that holds the lock cannot keep every other caller out for ADR 0005's 5 s; a read is at most its 2 s of permit and lock wait plus 0.5 s. (2) **Pre-authentication reserve:** of the 16 lookup permits, **4 are reserved for authenticated callers**; the bearer lookup (the only unauthenticated index read) takes one of 12 pre-auth permits first and then one of the 16, so a flood of unknown tokens holds at most 12 (form B). (3) **Downloads:** a download's segment row (and its one re-read after `ENOENT`) goes through the same permits and timed lock **under one absolute 2 s deadline per download**, waits fairly (FIFO) against the asynchronous readers, and answers `503` with `Retry-After: 5` at the deadline. (4) **A closure whose permit or lock arrives at or after its lock deadline does not run** (`Unavailable`): the deadline is checked before the first lock attempt and the clock is read again after every backoff sleep, before the next attempt, so a sleep that overshoots is a timeout. (5) **A write's permit wait is capped at its 2 s lock deadline** (D − 0.5 s), not at D: a permit that comes later would be refused anyway.

### 8. TLS

> Amended by ADR 0015 (#372): sections 8.1, 8.7 and 8.8 gain the proxy listener `remote.proxy_listen`, HSTS unconditional on it and the mode ceiling on the bind (ADR 0015 sections 1 to 4).

**8.1 Mandatory off loopback.** The listener is classified by `api.listen`: **loopback** is `127.0.0.0/8`, `::1` and the
IPv4-mapped forms of loopback; **everything else** (RFC 1918, unique-local, link-local, CGNAT with its opt-in, and every wildcard
including `0.0.0.0`, `::` and `::ffff:0.0.0.0`) is non-loopback. **Config load refuses a non-loopback `api.listen` unless both
`api.tls_cert_file` and `api.tls_key_file` are set**, with a typed error that names the keys and the observed cause ("`api.listen`
is not loopback and `api.tls_cert_file` / `api.tls_key_file` are not both set"), and no address (ERR-5, ERR-6). The existing bind
classes, `allow_unspecified_bind` and `allow_cgnat_bind` of ADR 0004 section 9 are unchanged and **layered under** this rule (a
bind must pass both); ADR 0015 (#375) adds the mode ceiling on top. Plain HTTP is served on a loopback listener only. The rule
covers the HTTP listener only (API, UI, HTTP live, `wss`, WebRTC signalling); camera protocols are not served by it.

> Amended by ADR 0015 (#372): the proxy listener `remote.proxy_listen` is loopback and plain HTTP behind `tailscale serve`, and the bind obeys the mode ceiling (ADR 0015 sections 1 to 3).

**8.2 Config keys** (`[api]`, task #287; absolute paths with the path rules of the other keys; all validation is pure, files are
opened by the shell through `wardenlens-fsutil`, SEC-4):

| key | default | rule |
|---|---|---|
| `api.tls_cert_file` | unset | absolute path of a PEM certificate chain; set together with the key or not at all |
| `api.tls_key_file` | unset | absolute path of a PEM private key |
| `api.allowed_origins` | `[]` | at most 16 entries, each at most 255 bytes, `scheme://host[:port]` with nothing else (no path, query, userinfo, wildcard, trailing slash); scheme `https`, or `http` **only for a loopback host** (`localhost`, `127.0.0.1`, `[::1]`); duplicates after normalisation refused; a **non-ASCII host is refused** (an IDN must be written in its ASCII `xn--` form, so the byte comparison of section 4.2 cannot be fooled by a lookalike) |
| `api.hsts_max_age_secs` | 86400 | 0 to 31536000; 0 sends `max-age=0` (the way to clear a browser's pin); the default is ADR 0010's one day, so a replaced household certificate or CA does not lock clients out for long |
| `auth.session_idle_secs`, `auth.session_absolute_secs` | 34560000, 0 (= none) | ranges and the rule when only one is set: ADR 0020 section 1 |

Further load-time refusals, each a typed variant with one test: a TLS listener on a **wildcard** address with an empty
`api.allowed_origins` (no origin could ever be derived, so no login could succeed); `idle > absolute` when `absolute` is not 0. There is no key to
turn off TLS on a non-loopback bind, to force `Secure`, or to disable the `Origin` check.

**8.3 Certificate and key loading.** Read through `wardenlens-fsutil` (a **final-component symlink is refused**, regular file, owned by the service user: the same fail-closed rule as the vault key, ADR 0006, decided here rather than relaxed for one path). Operators whose tool writes symlinks
(certbot's `live/` directory) point the config at a real file and refresh it with a deploy hook such as `install -m 0600 -o <service user>`; the 60 s poll of section 8.6 then picks it up. All checks and the read use **one opened descriptor** (`fstat` on that descriptor, never a path `stat` followed by a read). The
**key file** follows the vault key-file rule of ADR 0006 (refuse group or world access, `mode & 0o077 != 0`, including the
Docker-secret mode question that ADR 0006 leaves to #69); the certificate may be world-readable. Size caps (SEC-2): certificate
chain file at most 64 KiB and 4 certificates, key file at most 16 KiB and exactly one key. PEM is parsed with `rustls-pki-types`
(its built-in `PemObject`, observed in 1.15.1), so **`rustls-pemfile` is not needed**. Accepted keys are what the ~~`ring`
provider's~~ `load_private_key` (ADR 0016: of the `aws_lc_rs` provider; #295 re-observes the facts of M2 with it) loads (PKCS#8, SEC1 `EC PRIVATE KEY`, PKCS#1; ECDSA P-256 and P-384 and RSA; an encrypted key is a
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
- when a **fingerprint of either file** (`dev`, `ino`, `size`, `mtime_ns`, `ctime_ns`, taken with `fstat` on the descriptor the poll just opened with `O_NOFOLLOW`, and the read, if any, uses that same descriptor) differs from the loaded one, polled every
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
| non-loopback, TLS (mandatory) | any | yes | `__Host-wl_session`, `Secure` | sent (host rule below) |
| loopback, TLS | any | yes | as above | sent (host rule below) |
| loopback, plain, **behind `tailscale serve` or another TLS proxy** | yes | **yes** | as above | sent |
| loopback, plain, direct browser at `http://localhost` | no | no | `wl_session`, no `Secure` | not sent |
| non-loopback, plain | n/a | refused at config load (section 8.1) | | |

The second-to-last row is why the rule is not keyed on loopback: behind `tailscale serve` the listener is loopback and the
browser's origin is https.

**HSTS is owned here** (R6; ADR 0010 section 5's fixed `max-age=86400` line defers to this section, and carries a back-reference
note). `Strict-Transport-Security: max-age=<api.hsts_max_age_secs>` (**default `86400`**, range 0 to 31536000, **no
`includeSubDomains`, no `preload`**: the NVR must not pin its operator's other subdomains) is added to **every** response of the
router when `secure_origin` **and the request's host is not a local one**. A local host is, **after ASCII-lowercasing and stripping one trailing dot and any port**, `localhost`, any `*.localhost` name
or a loopback literal (`127.0.0.0/8`, `[::1]`, the mapped form), read from the `Host` header (`:authority` on h2); the header
never influences authentication, so a forged `Host` can only add or remove an HSTS header. Reason: HSTS is per host name and
covers **every port** (also for a LAN host name: it pins every other service on that name, which is why the default is one day and
there is no `includeSubDomains`), so `https://localhost:<port>` with HSTS would force https on every other development server on the
developer's `localhost`. For a loopback TLS listener the advice is to browse `https://127.0.0.1:<port>` (browsers ignore HSTS
for IP-literal hosts anyway), with that origin in `api.allowed_origins` or derived from the listener (section 4.2). A browser
ignores the header on a plain response and honours it when the proxy delivers it over https. Consequence to accept: with a local-CA certificate, a browser that lacks the CA hard-fails
instead of offering a click-through (intended, and the reason the recipe installs the CA). A mixed setup (loopback plain **and** an
https origin, browser at `http://localhost`) gets the Secure cookie, which Safari does not accept over `http://localhost`; use the
https origin.

> Amended by ADR 0015 (#372): HSTS is sent unconditionally on the proxy listener (ADR 0015 section 1).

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
  `tailscale serve` (the remote path). **Peers that reach a bridge-network container through `docker-proxy` all share one
  bridge-gateway peer key**, which is non-loopback and therefore hard-limited with one login request in flight for the whole LAN
  (section 5.1, Docker bridge; whether LAN peers keep their own addresses depends on Docker's NAT mode, stated there); that is a reason to prefer (b), where the real peer address is seen. **The live deployment of #70 must be migrated by the owner before any build with this rule
  is deployed to it** (Owner actions); #287/#295 must not be deployed there meanwhile.
- **The container health probe** (`wardenlens health`, ADR 0004 section 9) reads the config and, when the listener has TLS,
  speaks TLS to its own loopback address (the literal IP, so rustls sends **no SNI**; the server has one certificate and
  ignores SNI) offering ALPN **`http/1.1` only** (the probe is an HTTP/1.1 client, so it never negotiates `h2`), **without
  verifying the chain**: it sends no credential, reads a status line and nothing else, over loopback, and M2 shows a leaf cannot
  be pinned as a trust anchor. Today's probe is plain HTTP/1.1 with a `Host` header and no TLS; #295 adds the TLS path. The alternative, a second plain loopback
  listener that serves only health, was rejected as extra attack surface.
  **Amended by ADR 0016 (ruling R6): the probe no longer skips verification; it pins the certificate.** The passage above ("without
  verifying the chain") is superseded. `wardenlens health` reads the leaf of `api.tls_cert_file` (through `wardenlens-fsutil`, the
  same owner and mode checks as the server) and the handshake completes only if the server's end-entity certificate is byte-equal to
  it (`wardenlens-tls::pinned_probe_connector`; it skips the name, chain, validity-period and serverAuth EKU checks, and the TLS 1.3
  handshake signature is still verified against the pinned key; an expired leaf therefore passes the probe, consistent with risk 3), so it works for a
  loopback, wildcard or specific-address bind. No client in the workspace disables certificate verification.

> Amended by ADR 0015 (#372): with `remote.access = "tailscale"` `api.trusted_proxies` must not hold loopback, and the tailnet deployment is the proxy listener (ADR 0015 sections 1 to 4).

### 9. What is logged and never logged

Logged: login success and failure (peer, name digest, outcome), a login refused before the password check (#919: peer, reason, and the `Origin`
quoted, escaped and cut to 128 characters, never the name; one in 64, refused origins by a count of their own), logout, user create/disable/passwd/role (by the CLI; the stored change log is ADR 0020 section 9), TLS reload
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
  index no longer stops authentication (once the snapshot of section 7 is built; in form A, which runs today, it answers `503` at the 2 s
  deadline), and no credential holder can fill the blocking pool with index reads (#410); the UI gets one bootstrap call; TLS has one rule (mandatory off loopback) and one
  definition of `Secure`/HSTS that holds behind `tailscale serve`.
- Harder or accepted:
  - **The Docker deployment and any LAN deployment must configure TLS** before they start; `docs/deploy.md` and the compose
    files change (#329, #287, #295), and the live deployment needs the owner's migration first.
  - A local CA must be installed on each client device; an HSTS-pinned host with a missing CA hard-fails.
  - 64 MiB per login verification (weighted: at most 128 MiB at once, section 2.4).
  - A token or user created by the CLI is usable only after up to about 2 s.
  - The login throttle (section 5) is **hard per (username, full address) pair** (5) and per peer bucket (20 per IPv4 address or
    per IPv6 /64, whoever the peer is), **soft** for username-wide above 20, the loopback peer and the global bucket, with a **hard
    ceiling of 100 failures per username per 15 minutes**. Accepted trade-offs with the numbers: (a) online guessing is bounded at
    about **9,600 guesses per day per username**; (b) an attacker who reaches 100 failures per 15 minutes **locks that username**,
    the real user included (sessions, tokens and other usernames keep working; the owner recovers with `wardenlens user passwd <name>`
    or a restart, and the attacker can lock it again; a host browser login is not a recovery path); (b2) **a peer key that fills its 20
    failures, its own mistyped passwords and refused retries included, gets no new browser login for any username for up to 15 minutes**,
    everyone sharing that key too (an IPv6 /64, a Docker bridge-gateway key; not the soft loopback key, which is never peeked); `user passwd` does not clear it,
    recovery is at most 15 minutes or a restart (section 5.3 (b'')); (c) a compromised
    device inside the household's own /64 can lock IPv6 logins from that /64 for 15 minutes at a time (renewable; IPv4, loopback,
    sessions and tokens still work, and that attacker is already on the LAN); (d) a flood of fresh names or addresses is limited by
    the login admission and the hash permits (`503`), not refused as such, and a real user may get a `503` or `429` during an attack;
    (e) **any LAN host that can claim many addresses (IPv4 aliases in its subnet) can still deny new browser logins to everybody**,
    one slot-holding login per address (360 / (2 + 3h) addresses sustain it, about 135 to 140 at h = 0.2 s; **a holder of a valid account needs only 8**, because a correct
    login is never charged, and is stopped by `wardenlens user disable <name>`; every admitted login that ends without a verification costs
    its key one of 20 failures, so a key supplies at most 20 x (2 + 3h) s of slot time per window and 360 / (2 + 3h) keys are needed: 138.5 at
    h = 0.2 s, 94.7 at 0.6 s; after a parameter raise about 35 to 48 keys with legacy hashes; section 5.1); existing sessions, bearer tokens and the host CLI
    (`wardenlens token create --role admin`, `user passwd`) are unaffected; (f) one login in flight per key can block benign
    concurrent household logins on one IPv6 /64; (g) a peer inside the Tailscale IPv6 prefix is keyed on its **full address** (section
    5.3), so a node inside the tailnet that could obtain many tailnet addresses (ADR 0015 verifies it cannot) would get many buckets.
    Behind a proxy whose peer key collapses (ADR 0015 not yet configured) see risk 5.
  - A revocation can take up to 300 s (new requests) or 390 s (an open socket) when the refresher is stalled (section 7); otherwise about 2 s.
  - A login flood can occupy at most **8 of the 64** in-flight request slots (login admission, section 5.1), each for at most the
    body deadline (2 s) + the hash wait (2 s) + the hash + the rehash and insert steps (2.5 s each: 2 s lock wait + 0.5 s busy
    timeout), **about 10.6 s at the very worst (section 5.1)**, and is otherwise answered `503`.
  - HTTP/2 on the TLS listener enlarges the accept loop's attack surface (R3, R9 and #344 cover the bounds).
  - A key ends only if it was given an end date (ADR 0020 section 6); a session ends when it is not used.
- To do: the tasks of the table below; ADR 0004's back-reference; `docs/deploy.md` recipe and migration steps.

## Open risks and follow-ups

1. **The Rust Argon2id crate was not measured** (M1 is OpenSSL's C code). #292 measures it; outside 100 to 600 ms is reported to
   this ADR.
2. **Index reader.** The cache's reader needs a second read-only handle that ADR 0005's same-process registry currently refuses
   (`AlreadyOpenInProcess`); #291 amends ADR 0005 or the fallback of section 7 ships, which still fixes the request path. **Resolved by #434:** `Index::open_reader` (a distinct read-only `IndexReader` sharing both of the `Index`'s descriptors, the registry entry's and the `flock` dup, so none closes under a live connection; ADR 0005 section 5 carries the back-reference). **A live reader keeps the registry entry, so `Index::open` in the same process returns `AlreadyOpenInProcess` until every reader is dropped** (#293 and #447 hold the reader for the life of the process and open the `Index` first) and `Index::ensure_auth_keys`; the wiring is #447.
3. **Certificate expiry is not parsed** (no X.509 parser in the tree). A follow-up may add a parser or `rcgen`-side check and a
   warning at 21 days; until then expiry is the operator's calendar.
4. ~~**The health probe does not verify the chain** over loopback. Acceptable because it sends nothing secret; revisited if the
   probe ever sends a credential.~~ **Superseded by ADR 0016 (R6):** the probe pins the configured leaf certificate (section 8.8 note).
5. **Login throttling is in memory and per process**; a restart clears it. **Behind `tailscale serve` without `api.trusted_proxies`
   (ADR 0015 owns it) the peer key collapses to the one loopback key**, so: (a) the (username, peer) pair of one name is shared by
   every remote user, so a tailnet attacker can use that name's 5 failures per 15 minutes and refuse its real user; (b) the single
   login request in flight allowed per peer key means one tailnet attacker running one login at a time makes other tailnet users' **new**
   logins answer `503` most of the time (**a denial of new logins to everyone on that key, the host's own browser included**,
   because it shares the loopback key; existing sessions and bearer tokens are unaffected, and the recovery paths are the CLI,
   `wardenlens token create --role admin` and `wardenlens user passwd <name>`). Both stay until ADR 0015 configures `api.trusted_proxies`. The other accepted
   trade-offs are in Consequences: the hard ceiling of 100 failures per username (about 9,600 guesses per day per username, and a
   username lock for an attacker who can cause them, recoverable with `user passwd`), **and the peer-key fill: a key whose 20 failures
   are used up (a user's own typos and refused retries included) refuses every username from it for up to 15 minutes; `user passwd`
   does not clear it; recovery is at most 15 minutes or a restart. Possible future ticket: a CLI peer-unlock (it needs a channel into
   the running process, so it is not built here)** and the /64 lock for IPv6 logins from a compromised
   device in the household's own /64. **Aliases:** any LAN host that can claim **360 / (2 + 3h) addresses (h the measured hash median: about 135 to 140 at 0.2 s, about 95 at 0.6 s; about 35 to 48 with legacy hashes after a parameter raise, section 5.1)** (a valid-account holder, 8) can sustain a denial of new
   browser logins for everybody with slow, malformed or reset logins (section 5.1); each such login costs its key one failure, but there is no per-host bound. **Docker bridge:** peers behind `docker-proxy` share one hard-limited gateway key (sections 5.1 and 8.8).

> Amended by ADR 0015 (#372): the peer key behind `tailscale serve` is the proxy listener's own key (ADR 0015 section 4).

6. **No common-password list**; length 12 and Argon2id are the only defence against a weak password. A follow-up may embed a
   small denylist.
7. **Role and session facts live in the snapshot**, so a role change by the CLI applies within the poll bound, not instantly; a
   too-stale snapshot answers `503` for everyone. Both are deliberate (fail closed without logging everyone out). **When the
   refresher stalls, a revocation takes up to 300 s for new requests and up to 390 s for an open socket** (not 2 s, and not the
   30 s that ADR 0007 W1 and ADR 0008 section 6 assume; the timeline is in section 7); #390 carries the amendment note to ADR 0007.
8. **Browsers on the same host and port-sharing:** cookies ignore the port; the environment-named cookie (section 3.3) and the
   `Sec-Fetch-Site` rule cover production and staging. **A different service on a sibling port of the same host name can still
   set, overwrite or delete this cookie, `__Host-` included** (the prefix guarantees `Secure`, `Path=/` and no `Domain`, not
   port isolation): at best a denial of service (a planted duplicate makes the request unauthenticated, and section 3.3 does not
   answer with a clearing `Set-Cookie`), at worst a fixation of an attacker's own session. Do not host services an
   untrusted party controls on other ports of the NVR's host name. (ADR 0013: the staging instance has its own host name and
   certificate, not a port of this one, precisely so it is not such a service.)
9. **`tailscale serve` header trust** (what it forwards, whether `Origin` and `Host` pass unchanged) is ADR 0015's to verify; this
   ADR assumes `Origin` passes through, which is what browsers send and a proxy normally does not rewrite. **ADR 0015's checks
   must include that `Host` reaches the listener unchanged**: the HSTS rule of section 8.7 reads the request host, and a proxy
   that rewrites it to a loopback name would suppress HSTS (a downgrade of a defence-in-depth header, not of authentication).
   **A forwarded client address may replace the throttle key only when the proxy is authenticated in a way a local process cannot
   spoof** (for example a peer-credential check on a unix socket, or a secret the proxy adds); a bare `X-Forwarded-For` from any
   loopback process must not, or any local process could pick its own bucket. ADR 0015 defines that proof. **ADR 0015 must also
   verify that tailnet addresses are assigned by the coordination server and cannot be rotated by a node**, which is what lets
   section 5.3 key tailnet IPv6 peers on the full address, **and that addresses in the Tailscale prefix can arrive only over the
   tailnet interface**, including against a forged on-link route or a route advertised by another node: the key is by address
   alone, so a prefix address reachable by another path would let a LAN host pick its own buckets.

> Amended by ADR 0015 (#372): the header trust of `tailscale serve` is answered by ADR 0015 (sections 1 and 4).

10. **WebRTC** (spike #341) signals over this listener and so inherits sections 4 and 6; it adds no rule here.
11. **The 16 permits are not shared fairly between principals** (amended by #418). The unbounded index closures that stood here are closed
    by #410 and #420 (section 7 rule 4). A permit goes to the request that asked first, whoever sent it
    (`adv420_a_download_lookup_that_waits_first_is_not_passed_over_by_later_readers`), so one authenticated caller
    with many requests can hold all 16. While that lasts: other people's index requests and the store steps of logins wait, and answer
    `503` after 2 s; the event writer, which takes the same permits, tries again with a backoff (an open event's write is dropped after three
    attempts, its close writes the row); the storage tick and the set-up and index writes of a recorder that restarts take no permit, but wait
    without a deadline for the same lock. The blocking pool no longer fills, so they lose time and not their threads.
    In form A, which runs today, every authentication needs a permit as well, so the harm has two more effects. (1) **Streams of other people
    end:** the 30 s re-validations miss their 2 s, and after three failed periods in a row (about 90 s) event sockets, live tiles, clips and
    downloads close, the staging restream included; the attempts to connect again get `503`. (2) **An admin may not be able to revoke the
    credential in the browser.** With 64 requests in flight this takes about 31 ms of lock time per request (2 s / 64, not measured), so a slow
    disk or very heavy requests. Recording goes on.
    **Remedy: the command line on the host**, `wardenlens token revoke <id>` or `wardenlens user disable <name>`: another process, which takes no
    permit and waits only for SQLite's writer lock. The next request of that credential is `401`, and the streams of the others come back.
    **Accepted, without a cap per principal:** the home network is trusted, the users are few, every credential is given out by an admin, and a
    cap of 1 or 2 would make one page that sends several requests at once wait for itself. **It is looked at again when the service is
    opened to the internet** (remote access, ADR 0015); the cap belongs where the permits are taken (`IndexCell::acquire`).

## Owner actions

1. **Approve the new dependencies** (each recorded with `cargo info` and the full `cargo deny` result in the implementing PR, SEC-7,
   SEC-8; none is added by this ADR):

   | crate | version | licence | status |
   |---|---|---|---|
   | `argon2` (RustCrypto) with `password-hash` and `zeroize` features | not observed (not in the local cache); the 0.5 line is expected | MIT OR Apache-2.0 expected, not observed | #292 records version, licence, transitive crates, owners; `deny.toml` allows both expected licences |
   | `rustls`, `default-features = false`, features `ring`, `std`, `tls12` (the Tapo client of ADR 0012 needs `tls12`; the server pins 1.3) *[ADR 0012 section 6.2: TLS 1.3 only by default; `tls12` only after a recorded measurement]* | 0.23.46 observed (a 0.24.0-dev line also exists; use the stable one) | Apache-2.0 OR ISC OR MIT, observed; allowed | the stable line; shared with the Tapo client |
   | `ring` | 0.17.14 observed | `Apache-2.0 AND ISC` observed; both allowed | needs a C compiler in the build |
   | `rustls-webpki` | 0.103.16 observed | ISC, allowed | |
   | `rustls-pki-types` | 1.15.1 observed | MIT OR Apache-2.0, allowed | |
   | `untrusted` | 0.9.0 observed | ISC (`cargo deny` passed over it in M2) | |
   | `tokio-rustls` | not observed (not in the cache); the 0.26 line is expected | MIT OR Apache-2.0 expected, not observed | #295 records |
   | `rcgen`, **dev-dependency only**, `ring` feature (test certificates; the alternative is a committed key, which the leak scan would flag) | not observed | MIT OR Apache-2.0 expected, not observed | needed by #295's tests; optional later for `tls init` |

   > **Amended by ADR 0016:** the `rustls`, `ring`-feature, `tokio-rustls` and `rcgen` rows and the feature guard below are replaced by ADR
   > 0016 "Owner actions" (provider `aws_lc_rs`; the `deny.toml` ban on `aws-lc-rs`/`aws-lc-sys` is **not** added: it is replaced by a
   > `rustls` wrapper ban and a version ban). `ring` stays only for HMAC. ADR 0016 was accepted on 2026-12-04, when the owner approved its crates (#496).

   ~~**Feature guard (all rustls-adjacent crates):** `tokio-rustls`, `rcgen` and any other crate that selects a rustls crypto
   provider is declared with `default-features = false` and the `ring` feature; their defaults pull in `aws-lc-rs`/`aws-lc-sys`
   (rustls itself defaults to `aws_lc_rs`, observed). **Criterion for #295:** `deny.toml` `[bans]` gains `deny` entries for
   `aws-lc-rs` and `aws-lc-sys`, so a stray default feature fails `cargo deny`.~~ **Superseded by ADR 0016:** the feature guard
   is the other way round (`ring` is not selected for rustls; `tokio-rustls` `tls12`, `rcgen` `pem`, `crypto`, `aws_lc_rs`) and the
   #295 criterion is **removed**: `deny.toml` instead bans `rustls` and `tokio-rustls` outside `wardenlens-tls` and `rustls <0.23.46`.
   HMAC for the CSRF token and the log digest is
   `ring::hmac` (no `hmac` crate; `hmac` 0.12.1 and 0.13.0 are in the local cache as the alternative).

   Not needed: `rustls-pemfile` (PEM parsing is in `rustls-pki-types`), ~~`aws-lc-rs`~~ (superseded by ADR 0016: `aws-lc-rs` is the provider), an X.509 parser (risk 3), `arc-swap`.
   `webpki-roots` (CDLA-Permissive-2.0, **not** in the `deny.toml` allow list) must not enter the tree: no client verifier is
   built from it.
2. **Migrate the live deployment's config** (#70 instance) to TLS (section 8.8) or to a loopback listener behind `tailscale serve`
   **before** any build containing #287/#295 is deployed there. Agents do not touch it.
3. **Confirm the decisions that differ from the tickets and the 2026-11-28 text:** TLS 1.3 only; ALPN `h2` + `http/1.1`
   (amends #295's "ALPN offers only http/1.1" and ADR 0004's `http1_only`); the CSRF header on **every** UI request including GET
   (amends #297's "never to GET"); the environment-named staging cookie; no plain-HTTP escape hatch for containers.
4. **Install on client devices** the local CA created by the recipe (the operator's step; documented, not built).
5. **Tell the operator (docs/deploy, task #329) to add the LAN's global-unicast IPv6 prefix to `live.local_networks`** (ADR 0008
   section 8) if the household has one and wants its devices classed `Local` for HTTP live video: that list's default does not
   contain it. The login throttle of section 5 no longer uses that list, so this is for live classing only.
6. **Confirm the throttle trade-offs of section 5.3** (hard ceiling of 100 failures per username per 15 minutes, about 9,600
   guesses a day per username, and the username lock it permits; the /64 peer bucket for every IPv6 peer; the denial of new
   logins behind a collapsed proxy key until ADR 0015 configures `api.trusted_proxies`; **any LAN host with many addresses can deny
   new browser logins to everybody** (**360 / (2 + 3h) addresses sustain it: about 135 to 140 at h = 0.2 s, about 95 at 0.6 s, and about 35 to 48 with legacy hashes after a parameter raise**, section 5.1; **an account holder needs only 8, recovery `user disable <name>`**), **a peer key that fills its 20 failures with its own typos and refused retries (a post-body pair `429` or a username-ceiling `429` after the body is charged to it, 5.1) refuses every username from that key, everyone sharing it included, for up to 15 minutes, and `user passwd` does not clear it (recovery: at most 15 minutes or a restart; please confirm this explicitly)**, **tailnet IPv6 peers are keyed on their full address (so the
   tailnet's address assignment, which ADR 0015 verifies, bounds the buckets a node can obtain)**, and the host's own browser login is not a recovery path:
   recovery is the CLI (`token create --role admin`, `user passwd <name>`, which clears that name's counters but not a filled peer key) and sessions already open).
7. **HSTS is per host name and covers every port of it** (a LAN host name pinned by `https://nvr.example:<port>` is pinned for
   every other service on that name); `docs/deploy.md` says so next to the recipe.

## Downstream tasks

Existing tickets, each to receive an "Amended by ADR 0009" section. **#297's acceptance text "never to GET" contradicts ruling R2
and must be corrected there.**

| ticket | what this ADR fixes for it |
|---|---|
| #287 core config keys | section 8.2: `api.tls_cert_file`, `api.tls_key_file`, `api.allowed_origins`, `api.hsts_max_age_secs`, `auth.session_idle_secs`, `auth.session_absolute_secs` (plus ADR 0010's `ui.assets_dir`, `service.environment`); the non-loopback-needs-TLS refusal, the wildcard-needs-origins refusal, idle <= absolute; the `secure_origin` truth table of section 8.7 as a literal table test; origin-entry grammar |
| #290 core domain | `Role`, `Username` (section 2.2), `Principal` and its key, **`record_peer_failure` (the unverified-login charge, 5.1)**, session expiry at the exact ms, the **throttle policy** (section 5, **including the tailnet full-address key, the admission peek of the hard peer bucket, the clear on `password_changed_at_ms`/`disabled`/`role` only (timestamps removed, pending kept) in the proptest model**; section 5: reserve/commit API, hard (username, peer) pair 5, soft username-wide 20, loopback-peer-soft 20, soft global 60 per 15 min, soft refusal = over the limit AND the pair dirty, username-wide soft 20 + hard ceiling 100, pair on the full canonical address, peer bucket on the /64 for every IPv6 peer (not the ADR 0008 class), eviction rule, `Retry-After` as the minimum of two clocks, in-flight proptest with invariants (a) and (b) and every named case of section 5.3), the PHC newtype with redacting `Debug`, the **pure snapshot verdict** (section 7), the `Origin` normaliser and comparison (section 4.2, table tests), `secure_origin` |
| #291 index | section 2.7 DDL and migration (existing tokens to `viewer`), **a scoped `busy_timeout` setter restored by a drop guard (5.2; the ADR 0005 back-reference line)**, `auth_keys` and the `auth_generation` row with its triggers (not `data_version`), `PRAGMA foreign_keys = ON` on every connection and the user-delete cascade test, the second read-only handle (risk 2), `prune_expired(now)`, the `EXPLAIN QUERY PLAN` and schema assertions |
| #292 api codec and routes | Argon2id parameters and bounds (2.4), dummy verification (also for an out-of-bounds stored hash), 2-unit weighted semaphore, throttle reserve/commit wiring with the permit and the reservation moved into the blocking job, the 20-concurrent, cancelled-after-start and queue-full tests (section 5), the 4-waiter login queue (2.4), the 8-slot login admission before the body read with its pre-admission head checks, the 2 s body deadline, the **one-login-in-flight-per-peer-key counter**, **the admission peek of the hard peer bucket, the `408` peer failure and the unverified-login charge by the `LoginAdmission` drop guard** (5.1) with its 21-attempt tests, guard ownership and the 10 s request-future deadline (**restated from the measured h and L, 5.2**), the **timed lock helper with an injected clock and sleeper**, **the residual restated with the measured hash median h and the measured legacy time L (5.1 formula)**, the **0.5 s auth-path busy timeout**, the **`password_changed_at_ms`-conditional session insert**, the two-device rehash test and the best-effort rehash (5.2), 9-simultaneous and 64-slow-body wiring tests, CSRF token as HMAC with the per-install key (3.2, literal test vector), cookie exactly as 3.3 (get_all crumbs, no clearing header on a duplicate), bootstrap body 6.4, login rules (Origin required, JSON only, 4 KiB, `insecure_transport`), error codes 6.3, throttle wiring and the log line, `password`/`Cookie` never in trace |
| #293 auth layer | **the auth-write permits shared with ADR 0007's 16, the `last_seen` flusher, the bound of 26 threads for the request-path index closures (with rule 4) and the authentication closures, the flusher (sessions 512 + tokens 10,000, the session statement of ADR 0020 section 1 and NULL-safe `CASE` token updates keyed by id, `prune_expired` hourly, no `touch_last_used` on a request) and the 300-connection cancelled-request and flusher tests (section 7), the 503 for a too-stale snapshot before login admission**, order 6.1, route table 6.2 and its loop test (HEAD inherits, 405 with `Allow`, 404 after auth), the cache consumer and 2 s deadlines (section 7), CSRF/Origin/`Sec-Fetch-Site` (section 4), clearing the cookie, the mutation checks, adding `X-Wardenlens-Csrf` to the request sensitive list and a response-side layer for `Set-Cookie` (`Cookie` is already marked), the write-through overlay with the `last_seen` max-merge (section 7), `Public` routes matched before authentication, the login admission taken before the body (5.1): **the pre-admission head checks, the admission peek, the `408` peer failure and the unverified-login charge** (the layer owns the order, the guard is #292's), and the 2.5 s store timeouts (section 7) |
| #294 cli users | `user add/list/passwd/disable/delete/role` (**`passwd` sets `password_changed_at_ms = max(now_ms, old + 1)`**, 5.2), `auth rotate-csrf-key`, first admin only here, stdin/TTY passwords, `token create --role`, deletion of sessions |
| #295 TLS listener | **(provider, ban and health probe amended by ADR 0016: `aws_lc_rs`, no aws-lc ban, config from #497's `server_config`)** sections 8.1 to 8.6: loading and caps, key mode check, TLS 1.3 only, **ALPN `h2` + `http/1.1`**, handshake timeout, reload (`SIGHUP` and 60 s `fstat` fingerprint), final-component symlinks refused, health-probe TLS (no SNI, ALPN `http/1.1`, ~~no verification~~ **pins the configured leaf, ADR 0016 Decision 4a**), `rcgen` tests with ~~`default-features = false` + `ring`~~ (now `aws_lc_rs`, ADR 0016), ~~**criterion: `deny.toml` `[bans]` denies `aws-lc-rs` and `aws-lc-sys`**~~ (superseded by ADR 0016: removed), HSTS default 86400 never sent for local hosts; shares #344's connection bounds |
| #297 UI login | **the UI honours the `Retry-After` of a login `429` (peer key or username ceiling) and `503`**; the CSRF header on **every** request, the bootstrap body, `ui_bundle`, no web storage, return-route rule (ADR 0010 section 9) |
| #410 request-path index closures | section 7 rule 4: every request-path index closure (any route: the segment listing, `GET /api/v1/me/preferences` and the other index-reading routes; **the preferences `PUT` is section 7 rule 1's, #293**) takes the 16 lookup permits of ADR 0007 section 9 plus the timed lock of 5.2 and answers `503` at its deadline (2 s for a read, rule 1's figures for a write); the instrumented count of ADR 0007 W1 includes them; the rule 4 test of section 7; makes 26 the bound for the request-path index closures. **Done** (with #420); what remains is risk 11 |
| #447 serve wiring | `serve` builds the session routes from the config alone: the allowed `Origin` set of section 4.2 (the implied loopback or TLS-listener origins at the **bound** port, then `api.allowed_origins`), `secure_origin` of section 8.7, `service.environment`, the session lifetimes, `tls` = the listener itself terminates TLS (false until the TLS listener of ADR 0008 ships, so a plain listener refuses a non-loopback login), the bundle id of the UI actually loaded as `ui_bundle`; the CSRF key is created on first start and loaded on every start (`Index::ensure_auth_keys`, then `Index::csrf_key`; no `IndexReader` is held). **A key that cannot be created or read** (a corrupt row, no random source, a locked database) logs one `error` line with a fixed reason code and no key material; the service still starts and records, the token API works, and the cookie routes (`/api/v1/session`, `/api/v1/me/preferences`, every method) answer `503 unavailable`, **without `Retry-After`: the stand-in 503 is permanent until the operator repairs the row and restarts, so #297 must not poll it**; a stand-in response is marked so the trace layer logs it at `DEBUG` (the one start-up `error` line is the report; every other `5xx` keeps its `ERROR` line). The accept loop gives every request the socket's own peer as `ConnectInfo<SocketAddr>` |
| #329 deploy | **`docs/deploy.md` records what #329 OBSERVED on the deployed compose, from an IPv4 and an IPv6 client: whether default DNAT keeps LAN peers' own addresses or the traffic is relayed (`docker-proxy`, `iptables: false`, rootless built-in port driver, hairpin) so that peers share the bridge-gateway key (5.1)**; no port number is decided here; both projects follow section 8.1, mount their own certificate and key, and use distinct cookie names (3.3); the recipe and migration steps in `docs/deploy.md` |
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

> **Amended by ADR 0016:** Appendix A's key recipe and Appendix B's prototype and the M2 facts were observed with the `ring`
> provider. #295 re-observes them with `aws_lc_rs` (SEC1 key load, `keys_match`, TLS 1.2 refusal, ALPN, wrong name, IP SAN).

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

## Appendix C: Review history (finding to section)

### Round 1 (head 77f33b7), all three verifiers failed; round 2 changes

| finding (verifier) | resolution | section |
|---|---|---|
| CSRF token stored only as a digest cannot be returned by the bootstrap (security, adversary) | derived: HMAC-SHA256 of a per-install key over a domain label and the session id, recomputed per request; no CSRF column; key in `auth_keys`, rotation by CLI; "independent" dropped | 3.2, 2.7, 4.3, 2.6 |
| throttle is check-then-act (security, reviewer, adversary) | core reserve/commit with pending counted; in-flight proptest; 20-concurrent wiring test | 5 |
| global bucket allows a total lockout; collapsed peer behind `tailscale serve` (security, adversary) | global, username-wide and loopback-peer buckets are soft; the hard key is the (username, peer) pair; ADR 0015 named as owner; residual risk recorded | 5, risk 5, Consequences |
| real user cannot clear a throttled username (adversary) | pair key plus soft username-wide limit | 5 |
| IPv4-mapped peers (all) | `to_canonical` before throttle keying, ADR 0008 classing and the loopback test; table tests | 4.4, 5 |
| HSTS conflicts with ADR 0010's 86400 (adversary) | ADR 0009 owns it; default 86400, range 0 to 31536000; ADR 0010 section 5 back-reference | 8.2, 8.7, ADR 0010 |
| HSTS locks out localhost (adversary) | never sent for `localhost`, `*.localhost` or a loopback literal; 127.0.0.1 advice | 8.7 |
| `HEAD` and wrong-method codes contradict ADR 0008 (reviewer, adversary) | `HEAD` inherits the `GET` row, media rows `405` before any permit; unlisted method `405` + `Allow`; unknown path `404` after auth; loop test asserts all three | 6.1, 6.2, 6.3 |
| `aws-lc-rs` guard missing (reviewer, adversary) | `default-features = false` + `ring` on every rustls-adjacent crate; `deny.toml` bans as a #295 criterion | Owner actions, Downstream |
| log digest of the name (security) | HMAC with a random per-start key | 5 |
| h2 cookie crumbs (security) | `get_all`, joined, totals and cross-field duplicates, test | 3.3 |
| legacy-params timing oracle (security, adversary) | accepted and stated | 2.4 |
| stalled refresher: revocation up to 300 s (security, adversary) | stated in the cache section and risk 7; ADR 0007 W1 / ADR 0008 assumption amended via #390 | 7, risks 7 |
| weighted semaphore for stored params (reviewer) | 64 MiB units, stored `m` capped at 128 MiB | 2.4 |
| out-of-bounds stored hash runs the dummy (reviewer) | dummy runs, same `401` | 2.4, 2.5 |
| `data_version` is file-wide (reviewer, adversary) | `auth_generation` row bumped by triggers | 7, 2.7 |
| write-through race (adversary) | overlay tagged by generation, re-applied over older loads | 7 |
| fingerprint should use `fstat` (adversary) | one opened descriptor | 8.3, 8.6 |
| symlinks (adversary) | final-component symlink refused; deploy-hook advice | 8.3 |
| "existing layer only names Authorization" wrong (reviewer, adversary) | corrected; CSRF header and response-side `Set-Cookie` added | 3.7 |
| health-probe wording (reviewer) | no SNI, ALPN `http/1.1`, today's probe is plain | 8.8 |
| `user delete` and `PRAGMA foreign_keys` (reviewer) | added | 2.6 |
| global lockout in Consequences (reviewer) | rewritten | Consequences |
| login request schema (reviewer) | `{"username","password"}`, no other key | 6.2 |
| duplicate cookie must not clear; sibling-port case (adversary) | no clearing `Set-Cookie`; risk 8 extended | 3.3, risk 8 |

### Round 2 (head 10a0327), all three verifiers failed on the throttle; round 3 changes

| finding (verifier) | resolution | section |
|---|---|---|
| soft buckets act as hard ones, because the overflowing key always has a failure (security, reviewer, adversary) | a soft scope refuses on overflow only when the request's own (username, peer) pair has a failure or a pending attempt; proptest invariant restated; three named cases added | 5 |
| a cancelled login records nothing and frees the permit (security, reviewer, adversary) | `release` only if verification never started; the `OwnedSemaphorePermit` and the `Reservation` move into the blocking job, which commits itself; tests: N cancelled after start give at most 5 verifications and at most 2 concurrent hashes | 5, 2.4 |
| a commit after the 30 s expiry (security, reviewer, adversary) | still records the failure | 5 |
| login waits hold the API-wide in-flight slots (adversary) | at most 4 waiters beyond the 2 units, then an immediate `503` with `Retry-After: 5`; residual: at most 6 of 64 slots | 2.4, Consequences |
| the IPv6 /64 key collapses a home LAN (adversary) | /64 only outside `live.local_networks`; local-class and tailnet peers keyed on the full address | 5 |
| open-socket revocation bound and the W1 timeline (reviewer, adversary) | 390 s stated, timeline named, forwarded to #390 | 7, risk 7 |
| `Host` passthrough for HSTS (reviewer) | added to ADR 0015's checks | risk 9 |
| `rotate-csrf-key` plain `UPDATE`; trigger on `DELETE` of `api_tokens` (all) | stated | 3.2, 2.7 |
| `last_seen` in the write-through overlay (reviewer) | in the overlay; restart slack of about 90 s stated | 7 |
| `ring::hmac::verify` (security, reviewer) | the check uses it | 3.2 |
| `Public` routes ignore credentials; the cookie revoked at login (adversary) | stated | 3.5 |
| non-ASCII `allowed_origins` host; HSTS local-host test case and trailing dot (adversary) | refused; case-insensitive, one trailing dot stripped | 8.2, 8.7 |
| map eviction (security) | prefers nothing-pending keys with the oldest newest failure; amplification stated | 5 |
| ADR 0008 header still says the login ADR is not yet written (controller, reviewer) | now cites ADR 0009 | ADR 0008 header |

### Round 3 (head 29a0b80), all three verifiers failed on the login and throttle path; round 4 changes

| finding (verifier) | resolution | section |
|---|---|---|
| IPv6 keying through the ADR 0008 class misses a household's global prefix; per-address keys let one host rotate (security, adversary) | the throttle no longer uses `live.local_networks`; pair on the full canonical address, hard peer bucket on the IPv6 /64 for every peer (IPv4 full address), loopback soft; tests for a global-prefix LAN peer and rotation bounded at 20; Owner action to add the prefix for live classing | 5.3, Owner actions 5 |
| address rotation leaves per-username guessing unbounded, IPv4 aliases too (reviewer) | username-wide soft 20 plus a hard ceiling of 100 per 15 minutes (about 9,600 guesses a day per username); table fixed; trade-offs in Consequences and risk 5 | 5.3, Consequences, risk 5 |
| amplification text premise wrong (security, reviewer) | restated against the /64 peer bucket and the loopback key | 5.3 |
| slow-body logins hold the API in-flight slots for 30 s; "6 of 64" false (reviewer, security, adversary) | 8 login slots taken before the body read, 2 s body deadline, covers body, throttle, queue, hash and insert; residual restated as 8 of 64 for a bounded time; test with 64 slow bodies and a concurrent authenticated GET | 5.1, 2.4, 6.3, Consequences |
| clean-pair flood fills the queue (adversary) | at most 1 login request in flight per peer key at admission; residual honestly stated for a collapsed proxy key; ADR 0015 owner | 5.1, risk 5, risk 9 |
| proptest invariant contradicts the late commit (reviewer, security) | invariant (a) for reservations resolved before expiry, overshoot equals the expired-then-committed count, expiry logs a warning | 5.2, 5.3 tests |
| `passwd` racing a login lets a session outlive the change (adversary) | the session insert is conditional on the verified hash and `disabled = 0` in one transaction; the rehash is conditional too; race test | 5.2 |
| soft refusal precision; `Retry-After` (security, reviewer) | refuse exactly when over the limit and the pair is dirty; `Retry-After` is the minimum of two clocks | 5.3 |
| the 503 row (reviewer) | covers admission, the queue and the 2 s wait | 6.3 |
| `last_seen` overlay (adversary) | max-merge, only for sessions present in the new snapshot | 7 |
| `Public` routes matched first (adversary) | step 0 of the order of checks | 6.1 |
| rehash inside the job (adversary) | inside the same blocking job while it holds its units | 5.2, 2.4 |
| authenticated proxy for the forwarded throttle key (adversary) | added to risk 9 | risk 9 |
| HSTS covers every port of a LAN host (adversary) | stated; Owner action 7 | 8.7, Owner actions |
| tell the operator about the GUA prefix (adversary) | Owner action 5 | Owner actions |

### Round 4 (head 6a445b2), reviewer blocked, adversary broke it (security followed on the same points); round 5 changes

| finding (verifier) | resolution | section |
|---|---|---|
| the conditional insert contradicts the rehash and the commit order (reviewer, security) | the insert runs inside the job, after the rehash, against the hash left in place; `commit_success` only if a row was inserted; orphan rows accepted and counted toward the 8-per-user eviction; test after a parameter raise | 5.2 |
| the admission "pending" check reuses the throttle's term and is racy (reviewer, adversary) | a separate atomic per-key in-flight counter taken with the slot before the body read; the slot, per-key and permit guards all move into the job; distinct-peer tests plus 8 slow bodies from one address | 5.1, 5.3 tests |
| the username-lock recovery claim is false (reviewer, security) | a users-row change (`passwd`, disable) seen through `auth_generation` clears the name's counters; the attacker can re-lock; test | 5.3 |
| the 9,600/day bound depends on successes and eviction (reviewer) | `commit_success` does not clear the hard ceiling count; caveats stated | 5.2, 5.3 |
| 8 aliases with slow bodies deny new logins for free (adversary) | a 408 records one failure in the peer scope; residual (about 180 addresses sustain it) in 5.1, Consequences and Owner action 6 | 5.1, Consequences, Owner actions |
| "the owner can log in from the host" is false (adversary, security) | removed everywhere; recovery is the CLI and open sessions; host browser login is not a recovery path | 5.1, 5.3, Consequences, risk 5, Owner actions |
| tailnet IPv6 peers collapse into one /64 (adversary) | peers inside the Tailscale IPv6 prefix keyed on the full address (named by reference, ADR 0015 verifies); test; risk 9 | 5.3, risk 9 |
| per-slot hold time (reviewer) | includes the rehash store timeout and a legacy hash at the bounds: about 9.6 s worst case | 5.1 |
| one pending per /64 blocks benign family logins (adversary) | stated beside trade-off (a) | 5.1, 5.3, Consequences |

### Round 5 (head f10ef83), all three verifiers agreed on one major; round 6 (owner-authorised extra round) changes

| finding (verifier) | resolution | section |
|---|---|---|
| a 408 failure is recorded but admission never checks it, so 8 addresses keep the denial going and "about 180" is false (reviewer, security, adversary) | at admission, after the slot and the per-key guard and before the body read, peek the non-loopback hard peer bucket without reserving; at its limit: `429 too_many_attempts` with that scope's `Retry-After`, guards released at once; also covers a body finished at about 1.9 s; the 180-address residual restated (each key holds a slot at most 20 x 2 s = 40 s per window); #292 test | 5.1, 6.1, 6.3 |
| clear counters only on a real credential or role change (security, adversary, reviewer) | per-user-id diff of `password_changed_at_ms`, `disabled`, `role`; rehash does not bump `password_changed_at_ms`; a preferences PUT and a rehash clear nothing; test | 5.3 |
| the clear removes timestamps and keeps pending (adversary) | stated and added to the proptest model | 5.3 tests |
| there is no `user enable` (adversary) | removed | 5.3, Appendix C |
| leftover "pending attempt per peer key" wording (all) | "a login request in flight for the peer key" in 2.4, 6.3, risk 5(b), the eviction text and the table | 2.4, 5.3, 6.3, risk 5 |
| tailnet exception missing from Consequences, Owner action 6 and the #290 row (adversary) | added | Consequences (g), Owner actions 6, Downstream |
| Consequences hold time (reviewer) | cites section 5.1's 9.6 s | Consequences |
| the job holds `Mutex<Index>`, so its 2 s timeouts need a timed lock (adversary, reviewer) | timed `try_lock` loop with a 2 s deadline; a rehash timeout is `503` and releases the reservation; an insert timeout is `503` with a late row an orphan; a correct password is never counted as a failure; the request future also deadlines its await | 5.2 |
| tailnet prefix addresses must arrive only over the tailnet interface (security, adversary) | ADR 0015 obligation in risk 9 (forged on-link route, advertised routes) | risk 9 |
| the round-5 risk 9 and #290-row additions had not been applied (found while merging round 6) | applied now | risk 9, Downstream |

### Amendment #404 (after the owner-authorised round 6; reviewer BLOCK, security BLOCK, adversary BROKEN on one major)

| item (ticket #404, verifier) | resolution | section |
|---|---|---|
| unverified logins cost nothing: `400` at about 1.95 s, `413`, a post-body pair or username `429`, a client RST during the body read record no failure, so 8 addresses hold every login slot and the "about 180" residual is false (reviewer, security, adversary; scenarios A, B, C) | the slot, the per-key guard and a charge flag are one drop guard, `LoginAdmission`, armed at admission; dropped armed it records one peer-scope failure (`record_peer_failure`, peer scope only) **before** releasing the per-key guard and the slot; disarmed only when verification starts (it moves into the job) or on a server-side `503`; `Origin`, `insecure_transport`, `Content-Type` and `Content-Length` are checked before admission and charge nothing; the admission peek's own `429` charges nothing. Where the guard is disarmed differs from the ticket's literal "unless `try_reserve` was reached" in one place: a `try_reserve` refusal (scenario B) must charge, so the disarm point is the spawn of the job, not the call | 5.1, 6.1, 6.3 |
| the ~180-address residual (all of 5.1, Consequences (e), risk 5, Owner action 6) | restated with the arithmetic: at most 20 x 2.6 s = 52 s of slot time per key per window, 8 x 900 / 52 = 138.5, **about 140 addresses**; each figure is stated in 5.1 and the other places point to it | 5.1, Consequences, risk 5, Owner actions |
| #292 tests for the charge (reviewer, security) | one IPv4 address and 21 attempts in each of three cases (near-2 s `400`, post-body pair `429`, mid-body reset): the peer count rises by one per attempt, the 21st gets `429` at admission before the body and another address is admitted; also server-side `503`, correct password, pre-admission refusals charge nothing, and the charge precedes the guard release | 5.3 tests |
| store-step bound: the job holding `Mutex<Index>` can still wait `busy_timeout` 5 s (security, adversary) | the auth write path sets `busy_timeout = 500 ms` (scoped, restored by a drop guard; ADR 0005's 5000 ms stays the default, a back-reference line recorded by #291); a step is one `BEGIN IMMEDIATE` transaction: 2 s lock wait + 0.5 s = 2.5 s; "about 9.6 s" corrected to **10.4 s** (2 + 2 + 1.4 + 2.5 + 2.5) in 5.1, Consequences; the "2 s" of section 7 corrected to 2.5 s; `SQLITE_BUSY` in the insert is `503` plus `release`, never `commit_failure` | 5.1, 5.2, 7, 6.3, Consequences |
| guard ownership contradicts: 5.1 moves the slot guard into the job, 5.2 frees it at the request future's deadline (reviewer, security) | one owner at a time: before the spawn the request future owns the admission and the reservation; at the spawn all four guards move into the job; the request future owns none and awaits the job for at most 10 s (the job is bounded at 6.4 s); the deadline answers `503` and never frees the slot; tests | 5.2 |
| timed lock under-specified (reviewer, security) | `lock_until`: `try_lock`, backoff 1 ms doubling to a 10 ms cap, last sleep cut to the time left, one 2 s monotonic deadline set at entry, poison recovered with `into_inner` as `SharedIndex::lock`, injected `MonotonicClock` and `Sleeper` so the `503` branch is a TEST-5 test; "only the lock wait is bounded at 2 s" | 5.2 |
| rehash race: the insert conditioned on `password_hash` makes a concurrent rehash from a second device a `401` plus `commit_failure` for a correct password (adversary) | the insert is conditioned on `password_changed_at_ms` (and not disabled); `user passwd` sets `max(now, old + 1)`; the claim narrowed: a correct password is counted as a failure only when `passwd`, `disable` or `delete` raced the login; two-device test after a parameter raise | 5.2, Downstream (#294) |
| rehash failure: 2.4 "logged and ignored" against 5.2 `503` (security) | settled as best effort: a failure, a lock timeout, busy or zero rows is logged and ignored and the job continues to the insert; the old rehash `503` is removed | 2.4, 5.2, 7 |
| "one-pending-per-peer" in the #292 row (reviewer) | the in-flight wording, with the admission peek, the `408` peer failure and the unverified-login charge listed in #292 and #293 (and `record_peer_failure` in #290) | Downstream |
| Docker bridge (ticket) | peers through `docker-proxy` share one bridge-gateway key, non-loopback, hard-limited, one login in flight for the whole LAN; cross-referenced both ways | 5.1, 8.8, risk 5 |

### Amendment #404, round 2 (security PASS, reviewer PASS, adversary BROKEN on one major)

| finding (verifier) | resolution | section |
|---|---|---|
| refused retries (post-body pair `429`s) are charged to the user's own peer key, which then refuses every username from it, shared keys (a /64, the Docker bridge) included, and `user passwd` does not clear it (adversary, major) | the charge is kept (scenario B needs it) and the cost is stated: a peer key that fills its 20 failures refuses every username for up to 15 minutes; the recovery claim corrected to "at most 15 minutes or a restart", `user passwd` clears only the name's counters; trade-off (b''), Consequences (b2), risk 5, Owner action 6 asks the owner to confirm; no CLI peer-unlock (needs a cross-process channel), a possible future ticket in risk 5 | 5.3, Consequences, risk 5, Owner actions |
| the user-row read (reviewer, security, adversary) | the pair `(password_hash, password_changed_at_ms)` comes from the snapshot with no store call; units are sized from it before the spawn; the stale-snapshot consequence after `user passwd` and its bound (normally under 2 s, 300 s on a stalled refresher) stated; `prune_expired` is inside the insert transaction | 5.2 |
| `Reservation` drop-release order (adversary) | the reservation has its own drop-release and is dropped before the admission, which then charges and frees the key; test: a reset during the hash wait gives exactly +1 peer failure and nothing pending | 5.1, 5.2 |
| timed lock edge (adversary) | `LockTimeout` when `now >= deadline`; test with the fake clock exactly at the deadline | 5.2 |
| account-holder denial (reviewer, adversary) | a correct login is never charged, so a valid account holder needs only 8 addresses; recovery `user disable`; stated beside (e) and Owner action 6 | 5.1, Consequences, Owner actions |
| the residual figure (adversary, security) | "about 135 to 140"; uncharged queue-full and wait-timeout `503`s stated; the floor from the ceilings alone, 7,200 / (20 x 5.4 s) = about 67 | 5.1 |
| the hash permit held through store waits (reviewer) | the units are released after the job's last hash (the rehash's new hash included) and before the first store step; the 0.4 s wait restated; test | 2.4, 5.1, 5.2 |
| any store error in the insert (reviewer) | any store error is `503` plus `release`; zero rows stays `401` | 5.2 |
| "disarmed in exactly two ways" (reviewer, adversary) | three: spawn, server-side `503`, the peek's own `429`; the `408` failure is the guard's charge, the test asserts exactly n | 5.1 |
| #397 r3 minors (security, adversary): the form-B store writes abandon blocking threads | an abandoned closure ends at its own lock deadline, so the path's blocking threads are at most 64 + 1; a #293 thread-count test | 7, Downstream |
| Docker DNAT (security) | default iptables DNAT keeps LAN peers' addresses; only host-originated traffic and `iptables: false` use the gateway; `docs/deploy.md` (#329) says so | 5.1, 8.8, Downstream |

### Amendment #404, round 3 (security BLOCK, reviewer BLOCK, adversary BROKEN on one major)

| finding (verifier) | resolution | section |
|---|---|---|
| the form-B "64 + 1" blocking-thread bound is false: a dropped request frees its slot but its `spawn_blocking` closure runs on (300 and 328 live closures measured), and `last_seen` writes are off the request path (security, reviewer, adversary) | auth-path writes outside login jobs share ADR 0007's 16 lookup permits (acquire inside the deadline, released in the closure); one background `last_seen` flusher every 60 s with at most one closure; bound restated 16 + 8 + 1 + 1 = 26 (form B) and 16 + 128 for form A; a 300-connection cancelled-request test with an instrumented count | 3.4, 7, Downstream |
| a too-stale snapshot and login (security, reviewer, adversary) | login answers `503` before admission, uncharged, holding no slot; the 300 s bound of the stale-password window now holds | 5.1, 5.2, 6.1, 6.3, 7 |
| the floor is not "about 67" (reviewer, adversary) | the residual is a formula, keys = 360 / (2 + 3h) (138.5, 112.5, 94.7 for h = 0.2, 0.4, 0.6 s); the legacy floor after a parameter raise is about 32 to 40 keys; the queue-full and wait-timeout `503`s stay uncharged and why (a server stall must not charge honest users); #292 restates with measured h and L | 5.1, Consequences, Downstream |
| the rehash new hash missing from the hold table (reviewer) | job 1.4 + 0.2 + 2.5 + 2.5 = 6.6 s, worst case 2 + 2 + 6.6 = 10.6 s | 5.1, 5.2, Consequences |
| Docker cases (security, reviewer, adversary) | led with the condition; default DNAT, `docker-proxy` (host-originated, IPv6 client of a bridge without IPv6, `iptables: false`), rootless built-in port driver, container hairpin; #329 observes which applies from an IPv4 and an IPv6 client | 5.1, Downstream |
| "collapsed proxy key" in (b'') and (b2) (adversary) | removed; the loopback key is soft and never peeked, so a full loopback key refuses only dirty pairs; the ceiling `429` named in Owner action 6; #297 honours `Retry-After` | 5.3, Consequences, Owner actions, Downstream |
| 5.1 leftovers (adversary) | the hash permit is released after the last hash, "at the spawn" replaces "once verification starts" | 5.1 |
| 2 s against 2.5 s (adversary) | 2.5 s for write steps, 2 s for lookups and upgrades; one-line change and a history row in ADR 0007 section 9 | 7, ADR 0007 |

### Amendment #404, round 4 (security PASS, reviewer BLOCK, adversary BROKEN)

| finding (verifier) | resolution | section |
|---|---|---|
| "process-wide 26" is false: request-path routes (the segment listing, the preferences `PUT`) use a bare `lock()` (reviewer, security) | the 26 narrowed to the authentication path; rule 4: every request-path index closure takes the 16 permits plus the timed lock and answers `503` at its deadline, owned by #410 (p1, blocked by #404); risk 11 and a Downstream row; today's routes stated not to do it | 7 rules 3 and 4, risk 11, Downstream |
| the bearer `last_used_at_ms` touch is an unplaced auth-path write (adversary) | in the flusher with an in-memory per-token once-per-minute gate; dirty set 512 sessions + 10,000 tokens; no request calls `touch_last_used`; ADR 0004 back-reference line; bearer GETs stay `200` in the #293 test | 7 rule 2, tests, ADR 0004 |
| unnamed writers (security) | named in rule 1: logout delete and preferences `PUT` take the permit; revoke folded into the login insert transaction; `prune_expired` inside the flusher; the refresher awaits with no timeout, one closure in flight | 3.5, 3.6, 5.2, 7 |
| closure deadline from the request deadline; the logout deadline (security, reviewer) | D = 2.5 s from the request start; the closure's lock deadline is `min(start + 2 s, D - 0.5 s)` | 7 rule 1 |
| flusher statements (reviewer) | `max()` updates, never an upsert; ids leave the dirty set with the snapshot; test: logout then flush, the row stays absent | 7 rule 2, tests |
| the #329 row still said "state" DNAT; Owner action 6 and risk 5 still said only 135 to 140 (reviewer, security) | #329 OBSERVES and records; the formula 360 / (2 + 3h) and the legacy 32 to 45 in Consequences (e), risk 5 and Owner action 6 | 5.1, risk 5, Owner actions, Downstream |
| legacy floor (reviewer, adversary) | 3 other slots, 32 to 45 keys (L = 1.4 to 1.0 s); the 450-keys note is 90 / h | 5.1, Consequences |
| 5.1 wording and the backstop (reviewer, adversary) | "the job is spawned" replaces "verification starts"; the 10 s backstop must exceed the job bound by 3 s and #292 restates it from measured h and L | 5.1, 5.2, Downstream |
| the snapshot GET route and ADR 0007 W1 (reviewer) | `GET /api/v1/session` (cookie) and `GET /api/v1/openapi.json` (bearer) named; W1's counter counts the auth writes and the route closures | 7 tests, ADR 0007 |

### Amendment #404, round 5 (security PASS, reviewer BLOCK, adversary BROKEN)

| finding (verifier) | resolution | section |
|---|---|---|
| `max(last_used_at_ms, ?)` is `NULL` for a never-used token, so it is never written (reviewer) | the NULL-safe `CASE WHEN ... IS NULL OR ... < ?2 THEN ?2 ELSE ... END WHERE id = ?1` keyed by the token `id`; sessions keep the scalar `max` (the column is `NOT NULL`); test: a NULL token used once, flushed, non-NULL; back-reference lines in ADR 0005 and ADR 0004 (`touch_last_used` replaced by a batched flusher method) | 7 rule 2, tests, ADR 0005, ADR 0004 |
| risk 11 and rule 4 understate #410: no wedge is needed and one credential holder can take down the service (adversary) | the wedge precondition dropped; both consequences named (the refresher stops and everything is `503` within 300 s; login jobs stall holding hash units and slots) | 7 rule 4, risk 11 |
| the revoked-token test is wrong, a revoked token stays a row (adversary) | revoke is `revoked = 1`; the flusher writes only `last_used_at_ms`; test: flushed and still revoked | 7 rule 2, tests |
| the 26 scope (adversary) | the bound on request-path index and authentication closures; downloads, recorders, the storage tick and ADR 0007's writer named as outside it | 7 rule 3 |
| preferences owner and the GET source (reviewer, adversary, security) | the `PUT` is rule 1's (#293) and is in the Timeouts write-step list; `GET /me/preferences` reads the index (rule 4, #410); the #410 row drops the `PUT` | 7, Downstream |
| the lock deadline (reviewer, adversary) | `start + D - 0.5 s` (start + 2 s), start defined | 7 rule 1 |
| dirty only after authentication; the gate map bounded and pruned (security) | stated | 7 rule 2 |
| 5.2 revoke on zero rows (adversary) | the eviction and the revoke are skipped when the insert affects zero rows | 5.2 |
| the 500-row chunks are unmeasured (adversary) | stated; #293 measures and restates (ADR 0007 uses 250 and 256) | 7 rule 2 |
| the legacy floor: 35 to 48, assuming h about 0.2 s (reviewer, adversary) | stated at every occurrence | 5.1, Consequences, risk 5, Owner actions |
| the verdict wording, the flush lag, the comma, the header (reviewer, security) | "the authentication verdict never touches the index"; the lag is 60 s plus one flush duration; "rounds 1 to 5" | 7, 5.2, header |
| ADR 0007 "once #410 lands" (security, adversary) | W1's counter and the history row say so | ADR 0007 |

### Amendment #292 (measured Argon2id cost; verifier round 2)

| finding | resolution | section |
|---|---|---|
| h and L were estimates (the Rust crate was not measured) | measured with `argon2` 0.5.3: h = 0.16 s, legacy L = 0.95 s (1.10 s with the rehash hash); 5.1 restated: 2 + 3h = 2.48 s per verified wrong password, about 145 addresses for a sustained denial, legacy floor about 50 | 2.4, 5.1 |
| the 10 s backstop counted the unit wait, so the real job bound was about 2 + L + h + 5 = 8.1 s, under the 3 s margin (reviewer) | the backstop starts when the units are granted; the unit wait keeps its own 2 s bound and `503`; job bound L + h + 5 = 6.1 s | 5.1, 5.2 |
| a stored PHC string with no hash part, no salt or a salt under 8 bytes made the verification return at once, a timing oracle (adversary) | such a string is unusable (typed `BadSalt` / `BadHashLength`) and goes to the dummy; any other verification error also runs the dummy; the counter counts only a hash that ran | 2.4, 2.5 |
| the async store-step timeout does not bound the synchronous `TokenIndex` adapter (reviewer) | stated on the constant: the real bound is the timed lock and busy timeout of the wiring crate (#446) | 5.2 |

### Amendment #446 (login admission and the bounded store steps; verifier round 1)

| finding | resolution | section |
|---|---|---|
| the wait for hash units runs inside the spawned job, so a client reset during it is not a reset "before the spawn" (security, adversary) | **Decided: the code stays, the text changes.** The unit wait is the job's own. A reset during it does not cancel the job (the admission was disarmed at the spawn, the job holds all four guards): a **wrong password is charged once by the job** (`commit_failure`, which counts in the peer scope), a **right password is not charged** (it logs in; the session is an orphan, accepted), and a **wait that times out is the uncharged server-side `503`, exactly as for a client that stays connected**. The ADR's earlier "released and charged one failure" for a reset in the wait is withdrawn. **No attack gain:** the charge exists to price slot time that never reached a verification, and a login in the unit wait has already passed the body read and the throttle reservation (its pair, username and global scopes count it as pending, so it is bounded by those limits), holds its one slot for at most the 2 s wait that every connected client also holds, and is itself one of the 4 waiters; a client that resets there frees nothing early (the job keeps the slot until it ends) and gains no cheaper way to occupy a slot than staying connected, which is charged no more. Tests (#446): `disconnects_after_the_hash_started_leave_at_most_two_hashing_and_each_records_a_failure`, `adv446_a_reset_in_the_hash_wait_with_a_wrong_password_is_charged_once`, `adv446_a_reset_in_the_hash_wait_with_the_right_password_is_not_charged`, `adv446_a_reset_in_the_hash_wait_that_then_times_out_is_uncharged_and_leaves_nothing_pending`, and for the reset before the spawn `a_client_reset_during_the_user_read_releases_the_reservation_and_charges_once` | 5.1, 5.2 |
| the login's user read had no bound of its own and a wedged read held the slot until the 30 s `TimeoutLayer`, which then charged the peer (adversary) | the user read is a store step: `STORE_STEP` (3 s, above the adapter's 2.5 s so that the adapter's typed answer comes first) bounds it; a timeout is the `503` with `Retry-After: 5`, **disarms** the admission (a server-side stall is never charged) and releases the slot, the key and the reservation. The job proper with both steps at the backstop is `L + h + 2 x 3 = 7.1 s`, under the 10 s request deadline by 2.9 s (3.9 s with the adapter's bound) | 5.2 |
| the 64 slow-body test ran in waves of 8 (reviewer) | 64 at once through the real limit layers (64 in flight): 56 immediate `503`s (uncharged), 8 `408`s at 2 s with one charge each, an authenticated `GET` answers meanwhile | 5.3 tests |

### Amendment #490 (event socket re-validation)

| finding | resolution | section |
|---|---|---|
| the "16 + 128 = 144" bound of rule 3 followed ADR 0007's old second term (re-validation outside the permits) | superseded: re-validations take the authenticated share of the 16 permits, so the bound is 16 | 7 rule 3 |
