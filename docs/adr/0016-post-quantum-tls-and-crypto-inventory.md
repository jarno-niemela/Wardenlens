# 0016. Post-quantum TLS key exchange, crypto provider and crypto inventory

- Status: accepted (owner approved every "Owner actions" row on 2026-12-04, recorded on #496)
- Date: 2026-12-04
- Ticket: #496 (epic #495)
- Amends: **ADR 0009 Options item 5 "Crypto provider: `ring` or `aws-lc-rs`"** (cited as section C.5 in #496 and #295), **ADR 0009
  Owner action 1** (the `ring` feature set of `rustls`, `tokio-rustls` and `rcgen`, the "feature guard" and the criterion that
  `deny.toml` bans `aws-lc-rs` and `aws-lc-sys`) and the #295 row of ADR 0009's "Downstream tasks". ADR 0004 section 8 (crate
  map: one new crate, `tls`; the back-reference is in ADR 0004). Nothing else in ADR 0009 changes: TLS 1.3 only on the
  listener, ALPN, the certificate recipe and the `Secure`/HSTS rules stand.
- Defers to: ADR 0012 (the first outbound TLS client, #278) and ADR 0015 (the `tailscale serve` front end, #372), which are named,
  not decided, here.

Cameras are referred to by inventory id only; this ADR needs none. Hosts in examples are `*.example.test`. Every number below was
observed on this host on 2026-12-04 unless it says "not observed". The prototype of Appendix A lives outside the workspace
(`cargo fetch` of the crates the owner approved on 2026-12-04, recorded on #496) and its build directory was deleted afterwards.
**No crate was added to the workspace and `deny.toml` was not changed by this spike.**

## Context

The epic (#495) is "harvest now, decrypt later": the live WebSocket and the API cross the internet (owner ruling for #17), so a
recording of today's TLS traffic must not become readable when a quantum computer exists. Only the **key exchange** matters for
that: authentication (certificates) is checked at connection time and cannot be forged retroactively.

Facts that force a decision (each re-observed; see the measurements):

1. The tree has **no TLS yet**: `rustls` is not in `Cargo.lock` (base commit `0299385`); `ring` 0.17.14 is, as the HMAC
   implementation of `wardenlens-api` (`default-features = false`, feature `alloc`).
2. ADR 0009 chose `ring` as the rustls provider and made banning `aws-lc-rs`/`aws-lc-sys` a #295 criterion. **`ring` has no ML-KEM**:
   the rustls `ring` provider's `kx_groups` are `X25519, secp256r1, secp384r1` (observed), and the source of `ring` 0.17.14
   contains no ML-KEM or Kyber code (searched). In rustls 0.23.46 and 0.23.48, `X25519MLKEM768` exists only in the `aws_lc_rs`
   provider. ADR 0009, as written, therefore **blocks** post-quantum key exchange.
3. Wardenlens makes **no outbound TLS connection** today: ONVIF refuses `https` (ADR 0004 section 7), `rtsps` is refused and
   `retina` has no TLS. The ADR 0012 vendor client (#278) will be the first.
4. At-rest items are symmetric with 256-bit keys, or hashes (inventory below), so they are post-quantum adequate with no change.

## Options

### Question 1: provider

- **A. `aws_lc_rs` for rustls (`default-features = false`, features `aws_lc_rs`, `std`, `tls12`); drop the ADR 0009 aws-lc ban;
  `ring` stays for HMAC only.** Pros: the only provider with a complete hybrid group; one crate (`aws-lc-rs`) maintained by
  the AWS-LC team and shipped by rustls itself (no combiner of ours, SEC-7). Cons: a C/asm library (69 MiB of unpacked source in
  `aws-lc-sys`, 38 s to compile here), about 2.1 MB more in the binary, a larger licence expression, an advisory history (below)
  and two crypto libraries in one binary.
- **A2. As A, and also move the HMAC of `wardenlens-api` from `ring::hmac` to `aws_lc_rs::hmac`.** Removes `ring` from the graph
  (the prototype's `aws` build contains no `ring`). Cons: changes already-tested code of #292/#293 for no post-quantum gain.
  Chosen as a **follow-up** (Decision 1), not part of this decision.
- **B. Keep `ring` and add a PQ group from a third-party crate**, only if an audited crate provides the whole hybrid group. A
  self-written X25519 + ML-KEM combiner is rejected (SEC-7). **Not available:** `ring` has no ML-KEM; the RustCrypto `ml-kem`
  0.2.3 (in the local cache) states "The implementation contained in this crate has never been independently audited!"
  (its README, observed) and provides the KEM only, not a rustls `SupportedKxGroup`, so the combiner and the TLS wiring would be
  ours. A third-party rustls provider crate (for example a RustCrypto-based one) was **not observed**: it is not in the cache and
  was not approved for fetching. The advisory database cached on this host (3 Dec 2026) lists panics and wrong output in
  `libcrux-kem`, `libcrux-sha3` and a missing FIPS 203 input check in `pqcrypto-mlkem` (titles only; relevant to "audited" claims,
  not read further).
- **C. `ring` only, with PQ only through a TLS-terminating front end** (`tailscale serve`, Caddy, nginx). Rejected as the only
  path: ADR 0009 makes TLS mandatory on every non-loopback listener, so a LAN client of the in-process listener would never get
  PQ; and whether a given front end offers `X25519MLKEM768` is the operator's setting (not observed here). It stays supported
  (ADR 0009 section 8.8, loopback case).
- **D. Wait for a pure-Rust provider.** Rejected: no audited pure-Rust ML-KEM exists (B), and the exposure is retroactive: traffic
  recorded while we wait is the harm.
- **`rustls-post-quantum` (the crate).** Observed: `0.2.4` (for rustls 0.23; `cargo info` of the unqualified name shows
  `0.3.0-dev.2`, for rustls 0.24-dev). Its source says that before rustls 0.23.22 it provided ML-KEM, and that the ML-KEM
  groups **now live in rustls itself**. Version 0.2.4 only re-exports `MLKEM768` and `X25519MLKEM768` and adds, behind
  `aws-lc-rs-unstable`, experimental ML-DSA signature algorithms. **It adds nothing we need and is not adopted.**

### Question 2: groups and fallback

- **G1. Hybrid `X25519MLKEM768` first, then `X25519`, `secp256r1`, `secp384r1`; classical fallback always allowed.**
- G2. G1 plus `secp256r1MLKEM768` (the other hybrid rustls ships). Rejected: no benefit for browsers that send
  `X25519MLKEM768`, and one more group to keep in a table test; revisit if a FIPS-bound client appears.
- G3. G1 plus the pure `MLKEM768`. Rejected: a pure lattice KEM has no classical safety net while ML-KEM is new.
- G4. A strict `api.tls_require_pq` key that refuses classical-only clients. Rejected (below).
- G5. Do not set the list; take the provider default. **Rejected on a measured fact:** the default order **differs between
  rustls 0.23.46 and 0.23.48** (table M3) and changes what a default **client** negotiates (P-384 plus a HelloRetryRequest
  against a classical-only server at 0.23.48); `prefer-post-quantum` is "obsolete and has no effect" at 0.23.48 (its `lib.rs`).

### Question 3: where the TLS policy lives

- **T1. A new crate `wardenlens-tls`, the only workspace crate allowed to depend on `rustls`,** enforced by a cargo-deny `[bans]`
  `wrappers` entry (measured, M5). The provider, the group list, the TLS 1.3 / ALPN / no-client-auth / no-early-data server
  rules and the client config live in one place, so a test can fail when a second place builds its own config.
- T2. Put it in `wardenlens-api` or `wardenlens-cli`. Rejected: `api` takes `core` traits only (ARCH-3) and would grow a C
  crypto dependency its tests then carry; `cli` is the composition root and would be the second place that builds configs.
- T3. Put it in `core`. Rejected: `core` is pure and depends on no I/O or C crates.

## Decision

### 1. Provider: option A, with A2 as a follow-up

- `rustls` **0.23.x, at least 0.23.46** (RUSTSEC-2026-0349 is fixed in 0.23.46: below), `default-features = false`, features
  `aws_lc_rs`, `std`, `tls12`. The ADR 0009 feature guard now reads the other way round: **`ring` is not selected for rustls**
  (feature `ring` is off), `rcgen` (dev-dependency only) and `tokio-rustls` are declared with `default-features = false` and
  their `aws_lc_rs` / `tls12` features, because `rcgen`'s default feature set contains `ring` (observed: `default = [crypto,
  pem, ring]`) and `tokio-rustls`'s contains `aws_lc_rs` and `logging` (observed).
- **FIPS is out of scope.** The `fips` feature of `aws-lc-sys` selects the CMake builder, which needs CMake and Go
  (`builder/main.rs`, `cmake_builder.rs`, read, not built).
- **`ring` stays for HMAC** in `wardenlens-api` (`session_codec.rs`, `sessions.rs`), the only `ring` use. **Follow-up ticket
  (A2):** replace `ring::hmac` by `aws_lc_rs::hmac` (same names and shape) and drop `ring`, **after** #497 lands, so that one
  crypto library remains. It is not required for any post-quantum property and is not part of #497 or #295.
- `rustls-post-quantum` is **not** used.
- `prefer-post-quantum` is **not relied on**: it has no effect at 0.23.48 and decides the order at 0.23.46. The order is set
  explicitly (2).

### 2. Groups and fallback

`wardenlens_tls::provider()` is `aws_lc_rs::default_provider()` with `kx_groups` replaced by exactly this list, in this order. For a
rustls **server** the list decides membership only (the client's order wins, below); for a **client** it is the offer: first
group first, with a free second key share for the hybrid's `X25519` component (rustls 0.23.46 `client/hs.rs`):

| # | group | wire name | why |
|---|---|---|---|
| 1 | `X25519MLKEM768` | hybrid, 0x11EC | post-quantum; classical X25519 still protects it if ML-KEM falls |
| 2 | `X25519` | classical | default for every client without the hybrid |
| 3 | `secp256r1` | classical | clients and cameras with NIST curves only |
| 4 | `secp384r1` | classical | same |

- No pure `MLKEM768`, no `MLKEM1024`, no `secp256r1MLKEM768`. The names are checked by a **table test** (a reordering or a
  dropped or added group fails; #497).
- **Fallback is always allowed.** A client without the hybrid gets a classical group (M1: X25519 and secp256r1 clients
  complete). A client that offers *only* groups outside the list is refused with `NoKxGroupsInCommon` (M1, pure `MLKEM768`).
- **No `api.tls_require_pq` key.** It would be the "hybrid-only server" of M1: `X25519`-only clients get `NoKxGroupsInCommon`.
  Browsers and phones without the hybrid, `curl` builds, health probes and the Tapo client would be locked out by a setting that
  protects only one direction, and the operator can already see the negotiated group in the log (#497 asks for one `debug` field).
  **Revisit trigger:** every supported client offers the hybrid, or the owner asks for a fail-closed mode.
- **The rustls server follows the client's group order, not its own.** `choose_suite_and_kx_group` (rustls 0.23.46 `server/hs.rs`,
  read) walks the client's `supported_groups` in the client's order and takes the first one the server supports; the server's
  `kx_groups` decide **membership**, not preference. Observed (M1, M2): a server listing `[X25519, hybrid]` negotiates the hybrid
  with a client that lists it first, and a client that lists `X25519` first gets `X25519` and **no HelloRetryRequest** even from a
  server that lists the hybrid first. A HelloRetryRequest happens only when the group chosen this way has no key share
  (positive controls, M2). So a **server cannot upgrade a client**, and the order of Decision 2 is what a **client** (the
  outbound policy, #498) offers and what the table test pins; real browsers list the hybrid first and so get it. This is the
  server-side face of RUSTSEC-2026-0349 (a client that predicted an X25519 share after an attacker's ServerHello): it is why an
  *outbound* client must be rustls >= 0.23.46 and why `deny.toml` bans older rustls (Decision 3).

### 3. Where the policy lives: crate `wardenlens-tls`

- New crate `crates/wardenlens-tls`, created by #497. **Depends on no workspace crate**; depends on `rustls` (3rd party) and
  nothing that does I/O. It has no sockets and no file access; it builds in-memory configs. Public API (named in #497/#498):
  `provider()`, `server_config(resolver) -> Result<ServerConfig, TlsPolicyError>` (TLS 1.3 only, ALPN `h2` then `http/1.1`, no
  client auth, `max_early_data_size` 0), `client_config(roots, versions)` (#498). Typed errors (ERR-1, ERR-6).
- Dependents: `cli` only (it runs the accept loop with `tokio-rustls` and the `ServerConfig`). `api`, `core` and the adapters
  never name rustls.
- **Ban (the ADR 0009 aws-lc ban is replaced by these), in `deny.toml` `[bans]`, added by #497:**
  ```toml
  deny = [
    # Only the TLS policy crate may depend on rustls; tokio-rustls is its async adapter, used by cli (ADR 0016).
    { crate = "rustls", wrappers = ["wardenlens-tls", "tokio-rustls"] },
    # RUSTSEC-2026-0349 (key-share prediction downgrade) is fixed in 0.23.46.
    { name = "rustls", version = "<0.23.46" },
    # Only cli (the accept loop) and wardenlens-tls may depend on tokio-rustls.
    { crate = "tokio-rustls", wrappers = ["wardenlens-cli", "wardenlens-tls"] },
  ]
  ```
  Measured (M5, prototype copy of `deny.toml`): with the wrapper list lacking the direct dependent, `cargo deny check bans`
  fails and names it ("direct parent ... was not marked as a wrapper"); with it listed, `bans ok`; the version ban fires on
  `<0.23.47` against 0.23.46 and passes on `<0.23.46`. The `tokio-rustls` entry is **designed from the same mechanism and was
  not run**; #497 must show all three in the gate output. A dev-dependency on rustls in another crate (for instance a client in
  #499) is refused too: **#499's clients are built with `wardenlens-tls` helpers** (a `testing` cargo feature, dev-dependency
  only), so `cli` never names rustls.
- **ADR 0004 section 8 gains one row** (the back-reference is in ADR 0004):

  | crate | responsibility (one line) | depends on (workspace) |
  |---|---|---|
  | tls | rustls provider and the TLS 1.3 server and client configs; the only crate that may depend on rustls (ADR 0016); no sockets, no files | none; only `cli` depends on it |

### 4. Outbound clients (#278, #498)

The same provider and group list, an explicit root store (no `webpki-roots`: its CDLA-Permissive-2.0 licence is not in
`deny.toml`, ADR 0009), TLS 1.2 allowed **only** when ADR 0012 names a camera that needs it (the cargo feature `tls12` is on, as
ADR 0009 already asked). Classical fallback is allowed: cameras rarely offer the hybrid. #498 may wait until #278 builds the first
HTTPS client. No client in the workspace disables certificate verification.

### 5. Crypto inventory

The ticket's command, `git grep -nE 'Sha256|sha1|hmac::|Argon2|XChaCha20|getrandom::fill' -- 'crates/*/src'`, **returns nothing as
typed**: a wildcard pathspec does not match recursively. The rows below come from `-- 'crates/*/src/*'` at the base commit
`0299385` (matching lines in production code; test-only matches are summarised after the table). Key sizes were read from the
constants named in each row.

PQ status words: **adequate** = symmetric or hash with a 256-bit key or output (Grover's algorithm halves the exponent, leaving
about 128 bits of work); **n/a** = not a secret and not authentication (an identifier or an integrity check); **classical**
= broken by a large quantum computer, or weak anyway.

| # | call site (`crates/...`) | primitive | key / output size | PQ status | action |
|---|---|---|---|---|---|
| 1 | `wardenlens-secrets/src/record.rs:9,111,154` | XChaCha20-Poly1305 seal/open of vault records (ADR 0006) | 256-bit key (`KEY_LEN` 32), 192-bit random nonce, 16-byte tag | adequate | none |
| 2 | `wardenlens-secrets/src/key.rs:134` | `getrandom::fill`: vault key file | 32 bytes | adequate (OS CSPRNG) | none |
| 3 | `wardenlens-secrets/src/record.rs:110` | `getrandom::fill`: per-record nonce | 24 bytes (`NONCE_LEN`) | n/a (nonce) | none |
| 4 | `wardenlens-api/src/password.rs:15,434-476` | Argon2id (RustCrypto `argon2`, `m` 65,536 KiB, `t` 3, `p` 1) | 32-byte output (`OUTPUT_LEN`) | adequate (memory-hard; the quantum speed-up on the guess loop is at most the square root, while the cost is dominated by memory) | none |
| 5 | `wardenlens-api/src/password.rs:447` | `getrandom::fill`: Argon2 salt | 16 bytes (`SALT_LEN`) | n/a | none |
| 6 | `wardenlens-api/src/password.rs:306` | `getrandom::fill`: input of the dummy hash | 24 bytes | n/a | none |
| 7 | `wardenlens-api/src/session_codec.rs:45` | `getrandom::fill`: session id | 32 bytes (`SESSION_ID_BYTES`) | adequate | none |
| 8 | `wardenlens-api/src/session_codec.rs:51` | SHA-256 of the session id (all the store keeps) | 256-bit | adequate (a 256-bit random preimage: about 2^128 quantum work) | none |
| 9 | `wardenlens-api/src/session_codec.rs:56-94` | HMAC-SHA256 (`ring::hmac`): CSRF token | 32-byte per-install key | adequate | none now; A2 moves it to `aws_lc_rs::hmac` |
| 10 | `wardenlens-index/src/reader.rs:36,89,203` | `getrandom::fill`: the CSRF key generator | 32 bytes (`KEY_LEN`) | adequate | none |
| 11 | `wardenlens-api/src/sessions.rs:118,154-182` | HMAC-SHA256 (`ring::hmac`): login-log digest of a username | 32-byte in-memory key, generated at start | adequate (a pseudonym, not a secret) | none |
| 12 | `wardenlens-api/src/token.rs:16,50,70-71` | `getrandom::fill` token id and secret; SHA-256 of the secret is stored | id 8 bytes (public), secret 32 bytes, digest 256-bit | adequate | none |
| 13 | `wardenlens-api/src/ui/assets.rs:8,277,445` | SHA-256: UI bundle id and per-file integrity from the manifest | 256-bit | n/a (integrity of public files; an attacker able to write the bundle is outside this model) | none |
| 14 | `wardenlens-e2e/src/bundle.rs:10,28` | SHA-256: test-harness bundle digest | 256-bit | n/a (dev-only crate) | none |
| 15 | `wardenlens-onvif/src/wsse.rs:20,46,94` | **SHA-1** `PasswordDigest` of the ONVIF WS-UsernameToken (`nonce + created + password`) over **plaintext HTTP** on the LAN; `getrandom::fill` nonce | 16-byte nonce, 160-bit digest | **classical**, and a protocol fixed by the camera: the digest of a low-entropy password can be tested offline by anyone who sees the exchange | **residual** (below); cannot change on the camera side |
| 16 | `wardenlens-onvif/src/discovery.rs:200` | `getrandom::fill`: WS-Discovery message id (UUIDv4) | 16 bytes | n/a (an identifier) | none |
| 17 | `wardenlens-onvif/src/transport.rs:74` | `getrandom::fill`: retry jitter (a failing source gives 0) | 8 bytes | n/a (not security-relevant) | none |

Test-only matches (the same primitives; no production effect): `wardenlens-api` `password/tests.rs`, `sessions/tests.rs`,
`ui/tests.rs`, `token.rs` tests; `wardenlens-cli` `wiring/index/tests/ticket_446.rs`, `wiring/tests/sessions_447.rs`,
`wiring/ui/tests.rs`; `wardenlens-onvif` `tests/client.rs`, `tests/source.rs`; and `core`'s `catalogue/guard.rs` (a string
named `sha1` in a test). `wardenlens-cli` lists `sha2` in `Cargo.toml` but has no production call site (not otherwise used
there).

Not found by the pattern but part of the inventory (the ticket's list; each a **residual** or a **decision here**):

| # | item | status | action |
|---|---|---|---|
| 18 | **TLS key exchange** of the listener (#295) and the outbound client (#278): none exist yet | **migrate**: `X25519MLKEM768` first (Decisions 1 and 2) | this ADR; #497, #498, #295, #499 |
| 19 | **ECDSA / RSA certificates** (ADR 0009 certificate recipe: `server.key` is a SEC1 EC key) | classical, **authentication only**: forged only at connection time by a future adversary, so it cannot expose a past recording | **residual**; revisit when ML-DSA is accepted by WebPKI and browsers. Observed: `rustls-post-quantum` 0.2.4 ships *experimental* ML-DSA behind `aws-lc-rs-unstable`; not adopted |
| 20 | **TLS session tickets and resumption** | rustls resumes TLS 1.3 only with the client offering `psk_dhe_ke` (source: `server/tls13.rs`, `client/hs.rs`), so a resumed handshake does a **fresh** key exchange. Observed (M4): the second connection is `Resumed` and the group is again `X25519MLKEM768`. `max_early_data_size` is 0 by default (observed), so no 0-RTT | none; #497 sets `max_early_data` to 0 explicitly and tests it |
| 21 | **Plaintext camera RTSP and ONVIF** on the LAN | not encrypted at all (a classical and a PQ problem alike); camera protocols are not ours to change | **residual**; mitigated only by the operator's network design (not decided here) |
| 22 | **Tailscale WireGuard** (classical X25519) | not ours to change | **residual**; owner awareness only |
| 23 | **`tailscale serve` TLS front end** (ADR 0015, #372) | whether it offers `X25519MLKEM768`: **not observed** (no front end was run; not touched by this spike) | #329 states the check and #372 records the answer. The check, once a front end exists: `openssl s_client -groups X25519MLKEM768 -connect <host>:<port>` (OpenSSL 3.5 or newer) and read "Negotiated TLS1.3 group". Until then the in-process listener is the only path that is PQ by our own test |

### 6. Residuals

1. **Authentication is classical** (item 19). Harvest-now-decrypt-later does not apply to it; a future adversary can impersonate
   the server only at connection time, after quantum computers exist. Revisit trigger: browsers and the WebPKI accept ML-DSA
   certificates, or the owner moves to a private CA with PQ certificates.
2. **A client decides** (Decision 2, M2): a rustls server takes the first group of the client's list that it supports, so a
   client that lists `X25519` first stays classical. Not fixable server-side with the `kx_groups` order; no other policy switch
   was observed (not searched beyond `choose_suite_and_kx_group` and the `ServerConfig` fields read).
3. **Whatever sits in front** (`tailscale serve`, Caddy, nginx) sets the TLS key exchange of the hop it terminates (item 23); an
   operator who terminates TLS there gets that proxy's policy, and the hop from the proxy to the loopback listener is plain.
4. **Plaintext camera protocols and SHA-1 WS-Security** (items 15 and 21).
5. **Two crypto libraries until A2** (`ring` for HMAC, `aws-lc-rs` for TLS) and **an `aws-lc-sys` advisory history** (below): the
   gate (`cargo deny check` with the advisory database) is the control, and every advisory on `aws-lc-sys`, `aws-lc-rs` or `rustls`
   is a release blocker for the TLS-serving build.
6. **The builder image was not tried** (M7). #497 must build `aws-lc-sys` in the ADR 0003 builder stage (`rust:1.100.0-slim-bookworm`)
   before merging, and a failure is a finding against this ADR.

### 7. Supply chain (new crates and what they cost)

Measured on this host (4 cores, gcc 15.2.0, Rust 1.100.0), `cargo tree` over the prototype, `cargo info`, and `cargo deny` 0.22.0
with a **copy** of this repository's `deny.toml` and the cached advisory database (commit `7a3b44c`, 3 Dec 2026), `--offline`.

| crate | version | licence (`cargo info` or the file) | new vs `Cargo.lock` | build needs / notes |
|---|---|---|---|---|
| `rustls` | 0.23.46 (latest 0.23 seen: 0.23.48) | Apache-2.0 OR ISC OR MIT | new | pure Rust with the provider crate |
| `aws-lc-rs` | 1.19.0 | ISC AND (Apache-2.0 OR ISC) | new | wraps `aws-lc-sys` |
| `aws-lc-sys` | 0.47.0 | `ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0)`. Its `LICENSE` file: AWS-LC's own files `Apache-2.0 OR ISC`; BoringSSL and OpenSSL-derived code `Apache-2.0`/ISC; `mlkem-native` and `mldsa-native` `Apache-2.0 OR MIT OR ISC`; Fiat Cryptography and others `BSD-3-Clause` or `MIT` | new | **a C compiler only**: it built with gcc, with **no CMake, NASM or Go** on the host (`perl` is present but the `cc` builder does not call it; the CMake builder is used only for `fips`, `no-asm`, sanitizers and when the `cc` builder's dependency check fails). 69 MiB unpacked; **38 s** to build alone (83 s of CPU on 4 cores); 21.6 s for the whole `ring` prototype |
| `tokio-rustls` | 0.26.6 | MIT OR Apache-2.0 | new | needs `tokio` (already locked) |
| `rcgen` (dev-dependency only) | 0.14.10 | MIT OR Apache-2.0 | new | `default-features = false`, `pem`, `crypto`, `aws_lc_rs` |
| `rustls-webpki` | 0.103.17 (ADR 0009 observed .16) | ISC | new | resolved by the prototype |
| `rustls-pki-types` | 1.16.0 (ADR 0009 observed 1.15.1) | MIT OR Apache-2.0 | new | |
| `untrusted` 0.9.0, `subtle` 2.6.1, `zeroize` 1.9.2, `once_cell` 1.21.4 | | ISC; BSD-3-Clause; Apache-2.0 OR MIT; MIT OR Apache-2.0 | **already in `Cargo.lock` at these versions** | |
| `cmake` 0.1.58, `dunce` 1.0.5, `fs_extra` 1.3.0, `jobserver` 0.1.35 | | MIT OR Apache-2.0; CC0-1.0 OR MIT-0 OR Apache-2.0; MIT; MIT OR Apache-2.0 | new (build-dependencies of `aws-lc-sys`) | the `cmake` *crate* compiles but no `cmake` program is run |
| `rcgen`'s `pem` 4.0.0, `time` 0.3.55 (`deranged`, `num-conv`, `powerfmt`, `time-core`), `yasna` 0.6.0 | | MIT; MIT OR Apache-2.0; MIT OR Apache-2.0 | new | dev-only (through `rcgen`) |
| `cc` 1.12.0, `find-msvc-tools` 0.1.16 | | MIT OR Apache-2.0 | **version bump** (lock has `cc` 1.11.3) | |
| `rustls-post-quantum` | 0.2.4 (for 0.23); 0.3.0-dev.2 (for 0.24-dev) | Apache-2.0 OR ISC OR MIT | not adopted | |

- **Crates the `aws_lc_rs` choice adds over the `ring` choice** (the same prototype with `ring` features): `aws-lc-rs`,
  `aws-lc-sys`, `cmake`, `dunce`, `fs_extra`, `jobserver` (6 crates; the `ring` tree has 31 unique entries, the `aws_lc_rs`
  tree 36).
- **`cargo deny check`** (copy of `deny.toml`, `all-features = true`, both providers in one graph): **`advisories ok, bans ok,
  licenses ok, sources ok`**; with only the `aws` feature or only the `ringp` feature: the same. Warnings: `getrandom` has two
  versions; two licence exceptions of `deny.toml` (`xxhash-rust`, `base16`, ADR 0010) unused in the prototype. **No new licence
  and no `deny.toml` exception is needed.**
- **Advisory history** (cached database, titles only): `aws-lc-sys` RUSTSEC-2026-0044 to -0048 (March 2026: X.509 name
  constraints bypass, AES-CCM timing, `PKCS7_verify` bypasses, CRL scope), all patched in 0.38 or 0.39 (0.47.0 is newer);
  `aws-lc-fips-sys` two more; `aws-lc-rs`: none. `rustls`: RUSTSEC-2026-0285, -0346, -0347, -0348, **-0349** (patched in 0.23.45
  or 0.23.46); `rustls-webpki`: 2026-0049, -0098, -0099, -0104, -0382 (patched by 0.103.16). `ring`: 2025-0007 (withdrawn),
  2025-0009 (patched in 0.17.12), 2025-0010 (unaffected). Several of the `aws-lc-sys` entries concern X.509 and PKCS#7 code that
  rustls's verification path does not use (not verified further): they are a signal about size, not an exposure we can state.
- **Binary size** (stripped release, same handshake code, in-memory): `ring` build 2,122,912 bytes, `aws_lc_rs` build 4,267,528
  bytes: **+2,144,616 bytes (+101%)**. The `aws` binary also prints more measurements and runs the resumption case, so the real
  delta is slightly smaller; the order of magnitude is the point. Sizes with both libraries linked (option A in the workspace):
  not observed.

### 8. Verification obligations (for #497, #498, #295, #499)

1. The negotiated group is `X25519MLKEM768` on both sides for a client that offers it first; a classical-only client completes with
   its group (X25519, secp256r1); a client offering only a group outside the list fails with `NoKxGroupsInCommon` and the
   connection permit is released (#499). The group list has a **table test**; the order matters (M3).
2. A mutation run replaces the shared provider by a classical one and the hybrid assertion fails (#499).
3. `server_config` sets `max_early_data_size` 0 explicitly and a test shows it.
4. Every build of the TLS-serving binary runs `cargo deny check` with the advisory database; the three bans of Decision 3 are
   shown in the gate output.

## Measurements

Prototype of Appendix A (`rustls` `=0.23.46`, `aws_lc_rs`, in-memory client and server connections, TLS 1.3 only, synthetic
names under `example.test`, certificates from `rcgen` with a throwaway CA). "flights" = client-to-server write batches (2 = no
HelloRetryRequest, 3 = one); "HRR" = the HelloRetryRequest random is present in the server's first flight.

**M1. Negotiated group, server = the provider's default list (`X25519MLKEM768, X25519, secp256r1, secp384r1`)**

| client offers (share sent for the first) | result | group (client and server agree) | flights | HRR |
|---|---|---|---|---|
| default list | OK | `X25519MLKEM768` | 2 | no |
| `X25519MLKEM768` only | OK | `X25519MLKEM768` | 2 | no |
| `X25519MLKEM768, X25519` | OK | `X25519MLKEM768` | 2 | no |
| `X25519` only | OK | `X25519` | 2 | no |
| `secp256r1` only | OK | `secp256r1` | 2 | no |
| `MLKEM768` (pure) only | **refused**: `NoKxGroupsInCommon` | n/a | n/a | n/a |

| server | client | result | group | flights |
|---|---|---|---|---|
| classical only (`X25519, secp256r1, secp384r1`) | default list | OK | `X25519` | 2 |
| classical only | `X25519MLKEM768` only | **refused**: `NoKxGroupsInCommon` | n/a | n/a |
| `X25519MLKEM768` only | `X25519` only | **refused**: `NoKxGroupsInCommon` | n/a | n/a |
| `X25519MLKEM768` only | default list | OK | `X25519MLKEM768` | 2 |

**M2. HelloRetryRequest** (the client lists the hybrid group but sends only an `X25519` share: `kx_groups = [X25519, X25519MLKEM768]`)

| server | result | group | flights | HRR |
|---|---|---|---|---|
| default list (hybrid first) | OK | **`X25519`** | 2 | **no** |
| `[X25519, X25519MLKEM768]` | OK | `X25519` | 2 | no |
| `X25519MLKEM768` only (positive control) | OK | `X25519MLKEM768` | **3** | **yes** |
| `X25519` only, client `[secp256r1, X25519]` (positive control 2) | OK | `X25519` | 3 | yes |

Reading: **the rustls server does not send a HelloRetryRequest to upgrade a client** that sent a usable share; it sends one only
when it has no group the client sent a share for. The detector works (both controls).

**M3. Default `kx_groups` of the `aws_lc_rs` provider, by locked version**

| rustls | `default_provider().kx_groups` | `ALL_KX_GROUPS` |
|---|---|---|
| 0.23.46 (feature `prefer-post-quantum`) | `X25519MLKEM768, X25519, secp256r1, secp384r1` | `X25519MLKEM768, secp256r1MLKEM768, X25519, secp256r1, secp384r1, MLKEM768, MLKEM1024` |
| **0.23.48** (the feature is obsolete) | **`X25519MLKEM768, secp384r1, X25519, secp256r1`** | `X25519MLKEM768, secp256r1MLKEM768, secp384r1, X25519, secp256r1, MLKEM768, MLKEM1024` |

At 0.23.48 the same prototype, **default client against a classical-only server, negotiated `secp384r1` after a HelloRetryRequest
(3 flights)**; at 0.23.46 it negotiated `X25519` in 2 flights. Nothing else in M1 and M2 changed. Reading: the server takes the
first group of the client's list it supports (`secp384r1`, now second), and the client had sent shares only for the hybrid and its
free `X25519` component (`client/hs.rs`: a hybrid share is accompanied by its classical component's share), so the server
asked for a retry. The default order is not stable across patch releases and costs a round trip and a worse curve, which is why
Decision 2 sets it explicitly. The default cipher-suite list at 0.23.46 begins with
`TLS13_AES_256_GCM_SHA384`; `fips()` is false.

**M4. Resumption (default server, one client config, two connections):** connection 1 `Full`, `X25519MLKEM768`; connection 2
`Resumed`, `X25519MLKEM768`. `ServerConfig::max_early_data_size` = 0.

**M5. `cargo deny` bans (prototype copy of `deny.toml`, `--features aws`, `check bans`):**

| bans added | result |
|---|---|
| `rustls` wrappers `["wardenlens-tls", "tokio-rustls"]` (direct parent `pqproto` not listed) | **fails**; "direct parent 'pqproto' ... was not marked as a wrapper" |
| `rustls` wrappers `["pqproto", "tokio-rustls"]`, `rustls <0.23.46` | `bans ok` |
| as above with `rustls <0.23.47` | **fails** (0.23.46 banned) |
| `rustls` wrappers `["pqproto"]` only | **fails**, names `tokio-rustls` as the unlisted parent |
| `crate = "rustls@<0.23.46"` spelling | **wrong**: it banned 0.23.46; use `{ name = "rustls", version = "<0.23.46" }` |

**M6. Build (this host).** `aws-lc-sys` 0.47.0 built with gcc 15.2.0 and **no `cmake`, `nasm` or `go`** installed (`which` finds only
`gcc`, `cc` and `perl`): the build selected the `cc` builder (the objects are under `build/aws-lc-sys/.../out`). Cold build of
the whole `aws_lc_rs` prototype 40.3 s wall (89.9 s CPU, 4 cores); `aws-lc-sys` alone 37.9 s wall (82.8 s CPU); the whole `ring`
prototype 21.6 s wall (40.1 s CPU). Build directory size with the `aws` binary: 99 MiB.

**M7. Builder image (ADR 0003, `docker/Dockerfile` stage `builder`, `rust:1.100.0-slim-bookworm`): not measured in the builder
image.** A Docker build was out of scope for the spike. The Dockerfile's own comment says only that gcc and libc headers come
with the slim image; whether `aws-lc-sys` builds with that gcc (Debian 12's, not this host's 15.2) is **not observed**.

**M8. Alternatives.** `ring` provider `kx_groups`: `X25519, secp256r1, secp384r1`, no hybrid. `ring` 0.17.14: no ML-KEM text in its
source. `ml-kem` 0.2.3 (RustCrypto): "never been independently audited" (README), KEM only. `rustls-post-quantum` 0.2.4: re-exports
the two rustls groups, adds experimental ML-DSA only. rustls 0.24.0-dev.3 (cached): not built, not evaluated.

## Consequences

- Easier: post-quantum key exchange for every browser that offers `X25519MLKEM768` with no configuration; one place (`wardenlens-tls`)
  where any TLS policy is decided and one gate rule that keeps it so; the unmeasured default group order stops being an input.
- Harder: a C and assembly crypto library in the build (about 38 s and 2 MB in the binary, a long licence expression, an advisory
  history that the gate must keep watching), two crypto libraries until A2, and a builder-image step #497 must prove.
- Must now be done: amend ADR 0009 (done here: the back-reference) and ADR 0004 section 8 (done here); the owner approvals
  below; the Downstream edits.

## Owner actions

None of these crates is added by this ADR. Each needed the owner's recorded approval (SEC-8) and the date. The owner approved all rows on 2026-12-04 (recorded on #496), so the status is **accepted**:

| # | approval needed | what | recorded |
|---|---|---|---|
| 1 | new crate `aws-lc-rs` 1.19.0 and `aws-lc-sys` 0.47.0 (a C/asm library; composite licence in section 7, all components allowed by `deny.toml`; no exception) | provider | approved 2026-12-04 (#496) |
| 2 | new build-dependencies of `aws-lc-sys`: `cmake` 0.1.58, `dunce` 1.0.5, `fs_extra` 1.3.0, `jobserver` 0.1.35 | build only | approved 2026-12-04 (#496) |
| 3 | `rustls` 0.23.x (>= 0.23.46) with `aws_lc_rs`, `std`, `tls12`; `rustls-webpki` 0.103.17; `rustls-pki-types` 1.16.0 (`untrusted`, `subtle`, `zeroize` are already locked) (replaces the `ring` feature set of ADR 0009 Owner action 1) | TLS | approved 2026-12-04 (#496) |
| 4 | `tokio-rustls` 0.26.6, `default-features = false`, `tls12` | accept loop (#295) | approved 2026-12-04 (#496) |
| 5 | `rcgen` 0.14.10, **dev-dependency only**, `default-features = false`, `pem`, `crypto`, `aws_lc_rs`; with `pem` 4.0.0, `time` 0.3.55 and its four helper crates, `yasna` 0.6.0 | test certificates | approved 2026-12-04 (#496) |
| 6 | `cc` 1.12.0 and `find-msvc-tools` 0.1.16 (version bump of locked crates) | build | approved 2026-12-04 (#496) |
| 7 | **`deny.toml` changes**, made by #497: the three `[bans]` entries of Decision 3 (no licence exception) | policy | approved 2026-12-04 (#496) |
| 8 | **Decisions**: option A (and the A2 follow-up), no pure or P-256 hybrid group, no `api.tls_require_pq`, TLS 1.2 on the client only when ADR 0012 asks | | approved 2026-12-04 (#496) |
| 9 | **`rustls-post-quantum`**: not adopted (no approval requested) | | n/a |

`ring` is already approved (ADR 0009) and stays for HMAC until A2. Approval of a row is recorded on #496 with its date, and this
table is then amended.

## Downstream

Ticket edits to mirror (the controller applies them; none is applied by this ADR):

- **#295 (TLS listener):** provider is **`aws_lc_rs`, not `ring`**; the "do NOT add the ADR 0009 aws-lc ban" note stands and is
  now permanent (ADR 0009's ban is replaced by the `rustls` wrapper ban of Decision 3); `Blocked by` keeps #496 and #497; the
  config comes from #497's `server_config`; `tokio-rustls` is declared `default-features = false`, `tls12`; `rcgen` as in Owner
  action 5; the criterion "`deny.toml` `[bans]` denies `aws-lc-rs` and `aws-lc-sys`" of ADR 0009's table is **removed**. #295
  never names `rustls` in `cli/Cargo.toml`.
- **#497:** the crate is `wardenlens-tls`; add the three `deny.toml` bans (run all of them in the gate output); the table test
  of the four-group list; `max_early_data_size` 0 test; one `debug` log field with the negotiated group; **build `aws-lc-sys` in
  the ADR 0003 builder stage** (residual 6) and record the result; a `testing` cargo feature for the helper clients used by #499;
  update `Cargo.lock` with the crates of Owner actions 1 to 6.
- **#498:** same list; explicit root store; TLS 1.2 optional per ADR 0012; may wait for #278.
- **#499:** clients built through `wardenlens-tls`'s `testing` feature (cli must not depend on rustls directly: the ban); the
  mutation run of Decision 8.2.
- **#278 (ADR 0012, outbound client):** uses `wardenlens-tls`'s client config (same provider, same list); classical fallback is
  allowed; certificate verification is never disabled (a pinned camera certificate is a custom verifier inside `wardenlens-tls`,
  not a `dangerous()` call in `api` or a vendor crate); `rustls` >= 0.23.46 (RUSTSEC-2026-0349).
- **#329 (deploy note):** if the operator terminates TLS in front of the listener (`tailscale serve`, Caddy, nginx), that front
  end's TLS key-exchange policy decides post-quantum protection for the hop it terminates; check it with `openssl s_client -groups
  X25519MLKEM768 -connect <host>:<port>` (OpenSSL 3.5 or newer) and write the result down. The in-process listener is
  post-quantum by our own test (#499). Synthetic addresses only.
- **#372 (ADR 0015):** record whether `tailscale serve` offers `X25519MLKEM768` (item 23: not observed here).
- **A2 follow-up (new ticket, to file after #497 merges):** replace `ring::hmac` by `aws_lc_rs::hmac` in `wardenlens-api` and drop `ring`.

## Appendix A: prototype (outside the workspace; built `--release`, target directory deleted afterwards)

Layout: `Cargo.toml`, `src/common.rs`, `src/bin/aws.rs`, `src/bin/ringp.rs`. Built with `cargo build --release --features aws --bin
aws` and `--features ringp --bin ringp` (own `CARGO_TARGET_DIR`), `cargo deny --offline` with a copy of `deny.toml`.

`Cargo.toml`:
```toml
[package]
name = "pqproto"
version = "0.0.0"
edition = "2021"
publish = false

[features]
aws = ["rustls/aws_lc_rs", "rustls/prefer-post-quantum", "rcgen/aws_lc_rs", "tokio-rustls/aws_lc_rs"]
ringp = ["rustls/ring", "rcgen/ring", "tokio-rustls/tls12"]

[[bin]]
name = "aws"
path = "src/bin/aws.rs"
required-features = ["aws"]

[[bin]]
name = "ringp"
path = "src/bin/ringp.rs"
required-features = ["ringp"]

[dependencies]
rustls = { version = "=0.23.46", default-features = false, features = ["std", "tls12"] }
tokio-rustls = { version = "=0.26.6", default-features = false }
rcgen = { version = "=0.14.10", default-features = false, features = ["pem", "crypto"] }

[profile.release]
strip = true
opt-level = 3
lto = false

[workspace]
```

`src/common.rs`:
```rust
use std::io::Cursor;
use std::sync::Arc;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};

pub const HRR_MAGIC: [u8; 32] = [
    0xCF, 0x21, 0xAD, 0x74, 0xE5, 0x9A, 0x61, 0x11, 0xBE, 0x1D, 0x8C, 0x02, 0x1E, 0x65, 0xB8, 0x91,
    0xC2, 0xA2, 0x11, 0x16, 0x7A, 0xBB, 0x8C, 0x5E, 0x07, 0x9E, 0x09, 0xE2, 0xC8, 0xA8, 0x33, 0x9C,
];

pub struct Pki {
    pub chain: Vec<CertificateDer<'static>>,
    pub key_der: Vec<u8>,
    pub root: CertificateDer<'static>,
}

pub fn make_pki() -> Pki {
    // Synthetic names only (example.test).
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(rcgen::DnType::CommonName, "pq proto test CA");
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let ca_issuer = rcgen::Issuer::new(ca_params, ca_key);
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf_params = rcgen::CertificateParams::new(vec!["nvr.example.test".to_string()]).unwrap();
    let leaf = leaf_params.signed_by(&leaf_key, &ca_issuer).unwrap();
    Pki { chain: vec![leaf.der().clone()], key_der: leaf_key.serialize_der(), root: ca.der().clone() }
}

pub struct Outcome {
    pub client_group: Option<String>,
    pub server_group: Option<String>,
    pub version: Option<String>,
    pub client_flights: usize,
    pub hrr_seen: bool,
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

pub fn server_config(pki: &Pki, provider: Arc<rustls::crypto::CryptoProvider>) -> Arc<ServerConfig> {
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(pki.key_der.clone()));
    Arc::new(
        ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13]).unwrap()
            .with_no_client_auth()
            .with_single_cert(pki.chain.clone(), key).unwrap(),
    )
}

pub fn client_config(pki: &Pki, provider: Arc<rustls::crypto::CryptoProvider>) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(pki.root.clone()).unwrap();
    Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13]).unwrap()
            .with_root_certificates(roots).with_no_client_auth(),
    )
}

pub fn handshake(c: Arc<ClientConfig>, s: Arc<ServerConfig>) -> Result<Outcome, String> {
    let mut c = ClientConnection::new(c, ServerName::try_from("nvr.example.test".to_string()).unwrap()).unwrap();
    let mut s = ServerConnection::new(s).unwrap();
    let mut flights = 0;
    let mut hrr = false;
    for _ in 0..20 {
        let mut buf = Vec::new();
        while c.wants_write() { c.write_tls(&mut buf).unwrap(); }
        if !buf.is_empty() {
            flights += 1;
            s.read_tls(&mut Cursor::new(buf)).unwrap();
            s.process_new_packets().map_err(|e| format!("server: {e}"))?;
        }
        let mut buf = Vec::new();
        while s.wants_write() { s.write_tls(&mut buf).unwrap(); }
        if contains(&buf, &HRR_MAGIC) { hrr = true; }
        if !buf.is_empty() {
            c.read_tls(&mut Cursor::new(buf)).unwrap();
            c.process_new_packets().map_err(|e| format!("client: {e}"))?;
        }
        if !c.is_handshaking() && !s.is_handshaking() {
            return Ok(Outcome {
                client_group: c.negotiated_key_exchange_group().map(|g| format!("{:?}", g.name())),
                server_group: s.negotiated_key_exchange_group().map(|g| format!("{:?}", g.name())),
                version: c.protocol_version().map(|v| format!("{v:?}")),
                client_flights: flights,
                hrr_seen: hrr,
            });
        }
    }
    Err(format!("no progress after 20 rounds (HRR seen: {hrr})"))
}

pub fn show(label: &str, r: Result<Outcome, String>) {
    match r {
        Ok(o) => println!("{label}: OK version={:?} client_group={:?} server_group={:?} client_flights={} hrr={}",
            o.version, o.client_group, o.server_group, o.client_flights, o.hrr_seen),
        Err(e) => println!("{label}: FAIL {e}"),
    }
}

/// Two connections with one client config (shared resumption store) against one server config.
/// The first is pumped a few extra rounds so the NewSessionTicket messages are delivered.
pub fn resumption(c: Arc<ClientConfig>, s: Arc<ServerConfig>) -> String {
    let name = || ServerName::try_from("nvr.example.test".to_string()).unwrap();
    let mut out = String::new();
    for n in 1..=2 {
        let mut cc = ClientConnection::new(c.clone(), name()).unwrap();
        let mut sc = ServerConnection::new(s.clone()).unwrap();
        for _ in 0..8 {
            let mut buf = Vec::new();
            while cc.wants_write() { cc.write_tls(&mut buf).unwrap(); }
            if !buf.is_empty() { sc.read_tls(&mut Cursor::new(buf)).unwrap(); sc.process_new_packets().unwrap(); }
            let mut buf = Vec::new();
            while sc.wants_write() { sc.write_tls(&mut buf).unwrap(); }
            if !buf.is_empty() { cc.read_tls(&mut Cursor::new(buf)).unwrap(); cc.process_new_packets().unwrap(); }
        }
        out += &format!("conn{n}: kind={:?} group={:?}; ",
            cc.handshake_kind(), cc.negotiated_key_exchange_group().map(|g| format!("{:?}", g.name())));
    }
    out
}
```

`src/bin/aws.rs`:
```rust
#[path = "../common.rs"]
mod common;
use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use std::sync::Arc;

fn with_groups(groups: &[&'static dyn SupportedKxGroup]) -> Arc<CryptoProvider> {
    let mut p = aws_lc_rs::default_provider();
    p.kx_groups = groups.to_vec();
    Arc::new(p)
}
fn names(p: &CryptoProvider) -> Vec<String> { p.kx_groups.iter().map(|g| format!("{:?}", g.name())).collect() }

fn main() {
    let pki = common::make_pki();
    let def = Arc::new(aws_lc_rs::default_provider());
    println!("default kx_groups: {:?}", names(&def));
    println!("DEFAULT_KX_GROUPS: {:?}", aws_lc_rs::DEFAULT_KX_GROUPS.iter().map(|g| format!("{:?}", g.name())).collect::<Vec<_>>());
    println!("ALL_KX_GROUPS: {:?}", aws_lc_rs::ALL_KX_GROUPS.iter().map(|g| format!("{:?}", g.name())).collect::<Vec<_>>());
    println!("cipher_suites: {:?}", def.cipher_suites.iter().map(|c| format!("{:?}", c.suite())).collect::<Vec<_>>());
    println!("fips(default provider) = {}", def.fips());

    let server = common::server_config(&pki, def.clone());
    let x25519 = with_groups(&[kx_group::X25519]);
    let p256 = with_groups(&[kx_group::SECP256R1]);
    let hybrid_only = with_groups(&[kx_group::X25519MLKEM768]);
    let pure_mlkem = with_groups(&[kx_group::MLKEM768]);
    // Client lists the hybrid group first and X25519 second: sends only the hybrid share.
    let hybrid_x = with_groups(&[kx_group::X25519MLKEM768, kx_group::X25519]);
    // Client lists X25519 first, hybrid second: sends only an X25519 share, but advertises the hybrid.
    let x_hybrid = with_groups(&[kx_group::X25519, kx_group::X25519MLKEM768]);

    println!("--- server = default (prefer-post-quantum) ---");
    common::show("client default", common::handshake(common::client_config(&pki, def.clone()), server.clone()));
    common::show("client X25519MLKEM768 only", common::handshake(common::client_config(&pki, hybrid_only.clone()), server.clone()));
    common::show("client [hybrid, X25519]", common::handshake(common::client_config(&pki, hybrid_x.clone()), server.clone()));
    common::show("client X25519 only", common::handshake(common::client_config(&pki, x25519.clone()), server.clone()));
    common::show("client secp256r1 only", common::handshake(common::client_config(&pki, p256.clone()), server.clone()));
    common::show("client [X25519, hybrid] (X25519 share only, hybrid listed)", common::handshake(common::client_config(&pki, x_hybrid.clone()), server.clone()));
    common::show("client pure MLKEM768 only", common::handshake(common::client_config(&pki, pure_mlkem.clone()), server.clone()));

    println!("--- server = [X25519, secp256r1, secp384r1] (classical only) ---");
    let classical = with_groups(&[kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1]);
    let cserver = common::server_config(&pki, classical.clone());
    common::show("client default", common::handshake(common::client_config(&pki, def.clone()), cserver.clone()));
    common::show("client X25519MLKEM768 only", common::handshake(common::client_config(&pki, hybrid_only.clone()), cserver.clone()));
    common::show("client X25519 only", common::handshake(common::client_config(&pki, x25519.clone()), cserver.clone()));

    println!("--- server = [X25519, hybrid] (classical first) ---");
    let xs = with_groups(&[kx_group::X25519, kx_group::X25519MLKEM768]);
    let xserver = common::server_config(&pki, xs.clone());
    common::show("client default", common::handshake(common::client_config(&pki, def.clone()), xserver.clone()));
    common::show("client [X25519, hybrid]", common::handshake(common::client_config(&pki, x_hybrid.clone()), xserver.clone()));

    println!("--- server = hybrid only ---");
    let hserver = common::server_config(&pki, hybrid_only.clone());
    common::show("client X25519 only", common::handshake(common::client_config(&pki, x25519.clone()), hserver.clone()));
    common::show("client default", common::handshake(common::client_config(&pki, def.clone()), hserver.clone()));

    common::show("POSITIVE CONTROL for HRR: client [X25519, hybrid] (X25519 share only) vs hybrid-only server", common::handshake(common::client_config(&pki, x_hybrid.clone()), hserver.clone()));
    let p256_x = with_groups(&[kx_group::SECP256R1, kx_group::X25519]);
    let x_server = common::server_config(&pki, x25519.clone());
    common::show("POSITIVE CONTROL 2: client [secp256r1, X25519] (P-256 share only) vs X25519-only server", common::handshake(common::client_config(&pki, p256_x.clone()), x_server.clone()));
    println!("--- resumption (one client config, two connections, server default) ---");
    println!("{}", common::resumption(common::client_config(&pki, def.clone()), server.clone()));
    println!("server max_early_data_size default = {}", server_max_early(&server));
    // Recommended policy list from the ADR.
    println!("--- policy list [hybrid, X25519, secp256r1, secp384r1] both sides == default ---");
    let policy = with_groups(&[kx_group::X25519MLKEM768, kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1]);
    println!("policy == default order: {}", names(&policy) == names(&def));
}

fn server_max_early(s: &rustls::ServerConfig) -> u32 { s.max_early_data_size }
```

`src/bin/ringp.rs`:
```rust
#[path = "../common.rs"]
mod common;
use std::sync::Arc;
fn main() {
    let pki = common::make_pki();
    let p = Arc::new(rustls::crypto::ring::default_provider());
    println!("kx_groups (ring default): {:?}", p.kx_groups.iter().map(|g| g.name()).collect::<Vec<_>>());
    let s = common::server_config(&pki, p.clone());
    let c = common::client_config(&pki, p);
    common::show("ring default/default", common::handshake(c, s));
}
```

Output of `aws` (rustls 0.23.46; the cipher-suite line is shortened):
```
default kx_groups: ["X25519MLKEM768", "X25519", "secp256r1", "secp384r1"]
DEFAULT_KX_GROUPS: ["X25519MLKEM768", "X25519", "secp256r1", "secp384r1"]
ALL_KX_GROUPS: ["X25519MLKEM768", "secp256r1MLKEM768", "X25519", "secp256r1", "secp384r1", "MLKEM768", "MLKEM1024"]
cipher_suites: ["TLS13_AES_256_GCM_SHA384", "TLS13_AES_128_G ... (shortened)
fips(default provider) = false
--- server = default (prefer-post-quantum) ---
client default: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=2 hrr=false
client X25519MLKEM768 only: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=2 hrr=false
client [hybrid, X25519]: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=2 hrr=false
client X25519 only: OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=2 hrr=false
client secp256r1 only: OK version=Some("TLSv1_3") client_group=Some("secp256r1") server_group=Some("secp256r1") client_flights=2 hrr=false
client [X25519, hybrid] (X25519 share only, hybrid listed): OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=2 hrr=false
client pure MLKEM768 only: FAIL server: peer is incompatible: NoKxGroupsInCommon
--- server = [X25519, secp256r1, secp384r1] (classical only) ---
client default: OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=2 hrr=false
client X25519MLKEM768 only: FAIL server: peer is incompatible: NoKxGroupsInCommon
client X25519 only: OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=2 hrr=false
--- server = [X25519, hybrid] (classical first) ---
client default: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=2 hrr=false
client [X25519, hybrid]: OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=2 hrr=false
--- server = hybrid only ---
client X25519 only: FAIL server: peer is incompatible: NoKxGroupsInCommon
client default: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=2 hrr=false
POSITIVE CONTROL for HRR: client [X25519, hybrid] (X25519 share only) vs hybrid-only server: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=3 hrr=true
POSITIVE CONTROL 2: client [secp256r1, X25519] (P-256 share only) vs X25519-only server: OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=3 hrr=true
--- resumption (one client config, two connections, server default) ---
conn1: kind=Some(Full) group=Some("X25519MLKEM768"); conn2: kind=Some(Resumed) group=Some("X25519MLKEM768"); 
server max_early_data_size default = 0
--- policy list [hybrid, X25519, secp256r1, secp384r1] both sides == default ---
policy == default order: true
```
