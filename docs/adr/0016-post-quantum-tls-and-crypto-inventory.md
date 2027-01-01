# 0016. Post-quantum TLS key exchange, crypto provider and crypto inventory

- Status: accepted (owner approved every "Owner actions" row on 2026-12-04, recorded on #496)
- Date: 2026-12-04
- Ticket: #496 (epic #495)
- Amended by ADR 0013 (#279): section 3, ruling R2 (the dependents of `wardenlens-tls` gain `wardenlens-restream`, the staging restream client, pinned connector only, TLS 1.3 only, no new verifier code; **approved by the owner on 2026-12-06**) and the `tls` row of the crate map.
- Amends: **ADR 0009 Options item 5 "Crypto provider: `ring` or `aws-lc-rs`"** (cited as section C.5 in #496 and #295), **ADR 0009
  Owner action 1** (the `ring` feature set of `rustls`, `tokio-rustls` and `rcgen`, the "feature guard" and the criterion that
  `deny.toml` bans `aws-lc-rs` and `aws-lc-sys`), **ADR 0009 section 8.3 and Appendix A** (keys "the `ring` provider loads": the
  facts are re-observed with `aws_lc_rs`; Appendix B's prototype likewise), **section 8.8 and open risk 4** (the health probe pins
  the certificate instead of skipping verification) and the #295 row of ADR 0009's "Downstream tasks". ADR 0004 section 8 (crate
  map: one new crate, `tls`; the back-reference is in ADR 0004). Nothing else in ADR 0009 changes: TLS 1.3
  only on the listener, ALPN, the certificate recipe and the `Secure`/HSTS rules stand.
- Defers to: ADR 0012 (the first outbound TLS client, #278) and ADR 0015 (the `tailscale serve` front end, #372), which are named,
  not decided, here.
- Answered by ADR 0015 (#372): section 5 row 23 (the `tailscale serve` front end: not observed, ADR 0015 measurement M12).
- Amended by ADR 0012 (#278), **section 4** only: the Tapo client gets two camera-pin connectors (TLS 1.3 only unless a recorded measurement says otherwise), and the **enrolment connector** accepts any end-entity certificate while still verifying the handshake signature against the leaf it shows (ADR 0012 section 6). Extended by ADR 0012, **section 5**: inventory rows 24 to 32 (ADR 0012 section 4.4; 31 and 32 by #574).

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
   provider. At 0.23.48 the `ring` provider's group order is `secp384r1, X25519, secp256r1` and `rustls::crypto::ring` is
   `#[deprecated(since = "0.23.48", note = "no support for post-quantum algorithms")]` (source, read): rustls itself points away from
   `ring` for this. ADR 0009, as written, therefore **blocks** post-quantum key exchange.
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

- **T1. A new crate `wardenlens-tls`, the only workspace crate allowed to depend on `rustls` and on `tokio-rustls`,** enforced by
  cargo-deny `[bans]` `wrappers` entries (measured, M5) and by a source scan (Decision 3). The provider, the group list, the
  TLS 1.3 / ALPN / no-client-auth / no-early-data server rules, the client config and the health probe's connector live in one
  place, and the crate exposes **opaque types only**, so a second place cannot build its own config.
- T2. Put it in `wardenlens-api` or `wardenlens-cli`, or let `cli` use `tokio-rustls` directly (the round-1 design). Rejected:
  `api` takes `core` traits only (ARCH-3) and would grow a C crypto dependency its tests then carry; `cli` is the composition root
  and would be a second place that builds configs, and `tokio-rustls` re-exports rustls types, so a `tokio-rustls` dependent can
  name `rustls` types without a `rustls` dependency edge (the adversary's finding on round 1).
- T3. Put it in `core`. Rejected: `core` is pure and depends on no I/O or C crates.

## Decision

### 1. Provider: option A, with A2 as a follow-up

- **Exact feature lists** (one list; the prototype builds with exactly these):

  | crate | declaration |
  |---|---|
  | `rustls` 0.23.x, at least 0.23.46 (RUSTSEC-2026-0349 is fixed in 0.23.46) | `default-features = false`, features `aws_lc_rs`, `std`, `tls12` |
  | `tokio-rustls` 0.26.6 | `default-features = false`, feature `tls12` (nothing else: rustls's `aws_lc_rs` is selected by the line above; `cargo tree -e features` shows no `ring` feature and the prototype builds) |
  | `rcgen` 0.14.10 (dev-dependency) | `default-features = false`, features `pem`, `crypto`, `aws_lc_rs` |

  The ADR 0009 feature guard now reads the other way round: **`ring` is not selected for rustls, `tokio-rustls` or `rcgen`**.
  `rcgen`'s default feature set contains `ring` (observed: `default = [crypto, pem, ring]`) and `tokio-rustls`'s contains
  `aws_lc_rs` and `logging` (observed). **#497 adds a check** that no `rustls/ring`, `tokio-rustls/ring` or `rcgen/ring` feature is
  enabled: a gate step running `cargo tree -e features --workspace --all-features` and failing on a `feature "ring"` line under
  those crates (observed in the prototype: none for the `aws` graph).
  **The prototype also enabled `rustls/prefer-post-quantum`** (its `aws` feature), which this decided list omits. The feature only
  decides the default group **order** at 0.23.46 (and is obsolete at 0.23.48), so it affects only the "default list" rows of M1
  and M3's 0.23.46 row; Decision 2 sets the order explicitly, so the decided build does not depend on it.
- **FIPS is out of scope.** The `fips` feature of `aws-lc-sys` selects the CMake builder, which needs CMake and Go
  (`builder/main.rs`, `cmake_builder.rs`, read, not built).
- **The vendored AWS-LC is pinned** (section 7, "System AWS-LC detection"): `AWS_LC_SYS_USE_SYSTEM=0` and its target-suffixed form.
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
  **Revisit trigger:** every supported client offers the hybrid, or the owner asks for a fail-closed mode. **The cost of the
  fallback is stated in Residual 7:** on a classical connection the login password, bearer tokens and session cookies are exposed
  to a later decryption, not only past content.
- **The rustls server follows the client's group order, not its own, and it asks a client that listed the hybrid first for a
  retry.** `choose_suite_and_kx_group` (rustls 0.23.46 `server/hs.rs`, read) walks the client's `supported_groups` in the client's
  order and takes the first one the server supports; the server's `kx_groups` decide **membership**, not preference. If the group
  chosen this way has no key share, the server sends a HelloRetryRequest for it (`server/tls13.rs:222-237`, read). Observed (M1,
  M2): a client that lists the hybrid first completes with the hybrid **even when it sent only an X25519 share** (a
  HelloRetryRequest, 3 flights; the adversary's reproduction with a custom `ClientSessionStore::kx_hint` returning `X25519`,
  re-run in the prototype at 0.23.46 and 0.23.48); a client that lists `X25519` first gets `X25519` and no retry. So **our server
  protects a client whose key-share prediction went wrong** (the situation of RUSTSEC-2026-0349, whose fix is in the *client*,
  rustls >= 0.23.46): it is **not** the server-side face of that advisory. Only a client that itself **lists `X25519` before
  the hybrid** stays classical, and that is the client's choice. The order of this table is what a **client** (the outbound policy,
  #498) offers and what the table test pins; real browsers list the hybrid first and get it. #499 pins the retry behaviour
  (Decision 8.5) so a later rustls release that stops doing it fails the gate.

### 3. Where the policy lives: crate `wardenlens-tls`

- New crate `crates/wardenlens-tls`, created by #497. **Depends on no workspace crate**; depends on `rustls` and `tokio-rustls`
  (3rd party). It **creates no sockets and does no file I/O**: it builds in-memory configs and wraps a stream the caller passes in.
  Typed errors (ERR-1, ERR-6).
- **It is the only workspace crate that depends on `rustls` and on `tokio-rustls`, and it exposes opaque types only** (ruling R1).
  No `rustls` or `tokio-rustls` type appears in a `pub` signature and neither crate is re-exported. The public API (names are
  #497's and #498's; the rule is fixed here):
  - an **acceptor** newtype with `accept(stream)` for any `AsyncRead + AsyncWrite + Unpin` stream, returning an opaque TLS stream
    that is itself `AsyncRead + AsyncWrite` and reports the negotiated group (an own enum) and the ALPN protocol;
  - a **connector** newtype for outbound (#498), same shape;
  - a **config handle** built from an opaque server identity (certificate chain and key as bytes parsed inside the crate; no
    `ResolvesServerCert` in the public API), carrying TLS 1.3 only, ALPN `h2` then `http/1.1`, no client auth,
    `max_early_data_size` 0, and swappable for reload (#295);
  - `pinned_probe_connector(expected_leaf)` with an opaque `expected_leaf` type parsed from the PEM bytes of `api.tls_cert_file`
    (Decision 4a);
  - a `testing` cargo feature with helper clients and connectors for other crates' tests (dev-dependency use only), so no test
    names rustls either. Its exact helpers are in #497 criterion 1 (Downstream); #499 and #295 may extend it.
  `cli` passes its `TcpStream` in and gets an opaque TLS stream back (`TlsAcceptor` works over any stream, as the adversary showed).
- **Dependents (ruling R2, extended by ADR 0013 on 2026-12-06 with the owner's approval):** `cli`, the future ADR 0012 vendor adapter crate(s) (#278) and `wardenlens-restream` (ADR 0013, the staging restream client; the pinned connector only) may depend on `wardenlens-tls`, and use
  only its opaque types. `api`, `core` and the other adapters never depend on it and never name rustls.
- **Two enforcement layers, both required:**
  1. **`deny.toml` `[bans]`** (added by #497; the ADR 0009 aws-lc ban is replaced by these):
     ```toml
     deny = [
       # Only the TLS policy crate may depend on rustls or tokio-rustls (ADR 0016).
       { crate = "rustls", wrappers = ["wardenlens-tls", "tokio-rustls"] },
       { crate = "tokio-rustls", wrappers = ["wardenlens-tls"] },
       # RUSTSEC-2026-0349 (key-share prediction downgrade) is fixed in 0.23.46.
       { name = "rustls", version = "<0.23.46" },
     ]
     ```
     `tokio-rustls` itself depends on `rustls`, so it is a wrapper of the first entry; with the second entry its own dependents are
     restricted to `wardenlens-tls` (the earlier "wrapper warning" is correct by construction). Measured (M5, prototype copy of
     `deny.toml`): with the wrapper list lacking the direct dependent, `cargo deny check bans` fails and names it ("direct parent
     ... was not marked as a wrapper"); with it listed, `bans ok`; the version ban fires on `<0.23.47` against 0.23.46 and passes
     on `<0.23.46`. The `tokio-rustls` entry is **designed from the same mechanism and was not run**; #497 shows all three in
     the gate output, with a probe crate that depends on each (the gate fails) as the mutation check.
  2. **A source scan** (the required second layer, because a re-exported type needs no dependency edge): a test in
     `wardenlens-tls` (`tests/no_rustls_outside.rs`) walks **every file, of any extension, anywhere under `crates/` except
     `crates/wardenlens-tls`** (not only `*.rs` files in `src`, `tests`, `benches`, `examples` and `build.rs`, so a `#[path]` module or an
     `include!` of a stray file, even one named `x.inc`, is covered too), and fails on any
     occurrence of the tokens `rustls` or `tokio_rustls` (**comments count**: a scan cannot tell a comment from a string literal
     reliably, so no mention is exempt; other crates say "the TLS crate"). Its self-test seeds a temporary tree with each token
     in code, in a comment, in a `tests/` file, in a nested module and in a stray file outside any standard directory, and expects a
     failure for each. Optionally also clippy
     `disallowed-types` for `rustls::*` and `tokio_rustls::*` workspace-wide; the scan is the required part.
  3. **A public-API check inside `wardenlens-tls`** (#497 criterion): its public API names no `rustls::` or `tokio_rustls::` path.
     Preferred: a rustdoc-JSON test (`cargo +nightly rustdoc -- -Z unstable-options --output-format json` needs nightly, which the
     pinned toolchain is not, so this is used only if the toolchain allows it; no new crate either way). Otherwise a source test that
     `wardenlens-tls/src` has **no `pub use` of `rustls` or `tokio_rustls`** (also `pub extern crate`) and **no `pub fn`, `pub struct`
     field or `pub type` whose signature mentions a rustls or tokio-rustls item**, by grep over the item text. **Limit, stated:** a grep
     does not resolve type aliases or glob re-exports of a private module; the `pub use` check and review cover those.
- **ADR 0004 section 8 row** (the back-reference is in ADR 0004):

  | crate | responsibility (one line) | depends on (workspace) |
  |---|---|---|
  | tls | rustls provider and the TLS 1.3 server and client configs behind opaque types; the only crate that may depend on rustls or tokio-rustls (ADR 0016); no sockets, no files | none; `cli`, the ADR 0012 vendor adapter crate(s) and `restream` (ADR 0013, 2026-12-06) depend on it |

### 4. Outbound clients (#278, #498) and 4a. the health probe (pinned certificate)

The same provider and group list, an explicit root store (no `webpki-roots`: its CDLA-Permissive-2.0 licence is not in
`deny.toml`, ADR 0009), TLS 1.2 allowed **only** when ADR 0012 names a camera that needs it (the cargo feature `tls12` is on, as
ADR 0009 already asked). Classical fallback is allowed: cameras rarely offer the hybrid. #498 may wait until #278 builds the first
HTTPS client. **No client in the workspace disables certificate verification**; the health probe pins instead (4a).

**4a. The health probe pins the certificate (ruling R6).** The ADR 0009 section 8.8 probe (`wardenlens health`) is **not** a
non-verifying client. `wardenlens-tls` provides `pinned_probe_connector(expected_leaf)`, where `expected_leaf` is an opaque type
parsed (inside the crate) from the **PEM bytes of `api.tls_cert_file`**, which `wardenlens health` reads **through
`wardenlens-fsutil` through the same ADR 0009 section 8.3 loader as the server** (owner, no final-component symlink, one opened
descriptor, 64 KiB and 4-certificate caps), at each run, from the same file the server uses (the first certificate of the chain is
the leaf). **`wardenlens health` must run as the service user**: the Docker `USER` 10001 does; a host monitor running as root
would fail the owner check and report unhealthy. The handshake completes **only if the server's end-entity certificate is byte-equal to the
configured leaf**. The verifier **skips the name, chain, validity-period and serverAuth EKU checks; the TLS 1.3
handshake signature is still verified against the pinned key** (with the provider's algorithms), so the server must prove it holds
the leaf's key. An **expired leaf passes the probe** (consistent with ADR 0009 risk 3: expiry is the operator's calendar). **The
probe is pinned to TLS 1.3 only, matching the listener**, so the TLS 1.2 signature path cannot be reached. The group list is the shared one, ALPN
is `http/1.1` only, and the server name is the literal IP of the address probed (rustls sends no SNI for an IP). Because it does not
depend on a name or a loopback address, it works for **any bind address**: loopback, wildcard (probed through loopback) or a
specific LAN address (the probe targets the configured address as it is, `commands/health.rs`).
- **Rotation (corrects the ruling's earlier wording):** the file is read on every run, but the **server reloads only on SIGHUP or
  its 60 s fingerprint poll** (ADR 0009 section 8.6). So after a rotation the probe **fails until the server reloads** (up to one
  poll interval); while a reload keeps failing (a half-written pair, a key mismatch, an invalid file), or in the section 8.6 same-tick
  same-size residual until SIGHUP, it **fails on every run**. That is the intended signal: **what is served differs from what is on
  disk**. An unreadable or refused file also fails the probe.
- **Test obligations (#497 for the connector, #295 for the command):**
  1. the probe accepts the configured leaf;
  2. it refuses a different leaf **with the same name** (and a leaf that chains to the same CA);
  3. **it refuses a server presenting the configured leaf with a different private key** (`BadSignature`), **at every TLS version
     the probe allows, which is TLS 1.3 only** (a TLS 1.2 attempt is refused before any signature path); the test is the
     adversary's reproduction (scratchpad `pq-adv/r6/src/main.rs`: an impostor `CertifiedKey::new(vec![pinned_leaf], other_key)`),
     written through the `testing` feature of `wardenlens-tls` (an impostor-server helper);
  4. it refuses when the file is unreadable, **has the wrong owner, is a symlink, or is over the size cap**;
  5. it works against a specific-address bind (a server on a non-loopback test address is not available to tests, so the
     specific-address case is a unit test of the server-name derivation plus a loopback socket bound to `127.0.0.2`);
  6. (#295) the probe's failure message names **"pinned leaf mismatch"**, so it is distinguishable from a dead service, and the
     compose healthcheck **interval x retries exceeds 60 s** (the reload poll), so a rotation does not restart the container.

### 5. Crypto inventory

The ticket's command, `git grep -nE 'Sha256|sha1|hmac::|Argon2|XChaCha20|getrandom::fill' -- 'crates/*/src'`, **returns nothing as
typed**: a wildcard pathspec does not match recursively. The rows below come from `-- 'crates/*/src/*'` at the base commit
`0299385`, **plus row 17a**, which main gained afterwards (the same command at the merged head `2720491` finds one new production
file, `events_ws/message.rs`, and no other difference) (matching lines in production code; test-only matches are summarised after the table). Key sizes were read from the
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
| 17a | `wardenlens-api/src/events_ws/message.rs:181` | `getrandom::fill`: the WebSocket **epoch id** (a restarted service must not look like the one a client knew; the route refuses if the source fails) | 8 bytes (16 hex characters) | n/a (not a secret and not authentication; a collision is a correctness, not a confidentiality, matter) | none |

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
| 26 | `wardenlens-dahua` HTTP Digest (ADR 0012 4.4, #318) | MD5 (`md-5`) and SHA-256 (`aws-lc-rs`) answer to the camera's challenge, `qop=auth`; Basic only with the camera's opt-in | classical, over plaintext HTTP on the LAN; a protocol fixed by the camera | **residual**: SHA-256 is preferred when offered; a strong camera password |
| 29 | `wardenlens-dahua` client nonce (ADR 0012 4.4, #318) | `getrandom::fill`, 16 bytes | n/a | none |
| 31 | `wardenlens-cli/src/wiring/events/vendor/gate.rs`: fingerprint of a refused camera credential (ADR 0012 5.4, #783); the host fingerprint and the key id of ADR 0012 9.5 and 5.4 are not built yet | HMAC-SHA256 (`aws_lc_rs::hmac`), 256-bit key and output: adequate | none |
| 32 | the key of row 31 | today `hmac::Key::generate` with `SystemRandom`, in memory, new at each start; ADR 0012 9.5 makes it the vault entry `service:camera-fp-key`, 32 bytes of `aws_lc_rs::rand::fill`: adequate | none |

### 6. Residuals

1. **Authentication is classical** (item 19). Harvest-now-decrypt-later does not apply to it; a future adversary can impersonate
   the server only at connection time, after quantum computers exist. Revisit trigger: browsers and the WebPKI accept ML-DSA
   certificates, or the owner moves to a private CA with PQ certificates.
2. **A client that lists `X25519` before the hybrid stays classical** (Decision 2, M2): the server takes the first group of the
   client's list that it supports. A client that lists the hybrid first and sends only an X25519 share **is** upgraded by a
   HelloRetryRequest (observed), so the server is not the weak side of RUSTSEC-2026-0349; the client's own list is. Not fixable
   server-side; no other policy switch was observed (not searched beyond `choose_suite_and_kx_group`, `server/tls13.rs` and the
   `ServerConfig` fields read).
3. **Whatever sits in front** (`tailscale serve`, Caddy, nginx) sets the TLS key exchange of the hop it terminates (item 23); an
   operator who terminates TLS there gets that proxy's policy, and the hop from the proxy to the loopback listener is plain.
4. **Plaintext camera protocols and SHA-1 WS-Security** (items 15 and 21).
5. **Two crypto libraries until A2** (`ring` for HMAC, `aws-lc-rs` for TLS) and **an `aws-lc-sys` advisory history** (below): the
   gate (`cargo deny check` with the advisory database) is the control **only with the build pin** (`AWS_LC_SYS_USE_SYSTEM=0`,
   Decision 1 and section 7): without it a system AWS-LC found by build-script detection would be linked instead of the vendored
   source that `cargo deny` and the advisory database describe. Every advisory on `aws-lc-sys`, `aws-lc-rs` or `rustls` is a
   release blocker for the TLS-serving build.
6. **The builder image was not tried** (M7, deferred to #497 by the controller's ruling on #496, 2026-12-04): #497 must build
   `aws-lc-sys` in the ADR 0003 builder stage (`rust:1.100.0-slim-bookworm`) as an acceptance criterion, and a failure is a
   finding against this ADR.
7. **Classical fallback exposes credentials, not only past content.** On a connection that falls back to `X25519`, `secp256r1`
   or `secp384r1`, a future quantum adversary who recorded it can recover everything in it: the login password, bearer tokens
   and session cookies as well as the video and API data. A recorded classical session's credentials stay valid only until
   revoked or rotated, so a long-lived bearer token is the most exposed item; this is the reason G4 (`api.tls_require_pq`) was
   weighed, and the reason it is a revisit trigger rather than a closed question. Mitigation, not a fix: prefer the hybrid-capable
   path (browsers listed first get it), rotate tokens, and the login password is Argon2id-hashed only at rest.

### 7. Supply chain (new crates and what they cost)

Measured on this host (4 cores, gcc 15.2.0, Rust 1.100.0), `cargo tree` over the prototype, `cargo info`, and `cargo deny` 0.22.0
with a **copy** of this repository's `deny.toml` and the cached advisory database (commit `7a3b44c`, 3 Dec 2026), `--offline`.

| crate | version | licence (`cargo info` or the file) | new vs `Cargo.lock` | build needs / notes |
|---|---|---|---|---|
| `rustls` | 0.23.46 (latest 0.23 seen: 0.23.48) | Apache-2.0 OR ISC OR MIT | new | pure Rust with the provider crate |
| `aws-lc-rs` | 1.19.0 | ISC AND (Apache-2.0 OR ISC) | new | wraps `aws-lc-sys` |
| `aws-lc-sys` | 0.47.0 | `ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0)`. Its `LICENSE` file: AWS-LC's own files `Apache-2.0 OR ISC`; BoringSSL and OpenSSL-derived code `Apache-2.0`/ISC; `mlkem-native` and `mldsa-native` `Apache-2.0 OR MIT OR ISC`; Fiat Cryptography and others `BSD-3-Clause` or `MIT` | new | **a C compiler for the vendored source, and nothing else observed**: it built with gcc, with **no CMake, NASM or Go** on the host (`perl` is present but the `cc` builder does not call it; the CMake builder is used only for `fips`, `no-asm`, sanitizers and when the `cc` builder's dependency check fails). **Unless pinned, `build.rs` first tries to link a system AWS-LC** (see "System AWS-LC detection" below). 69 MiB unpacked; **38 s** to build alone (83 s of CPU on 4 cores); 21.6 s for the whole `ring` prototype |
| `tokio-rustls` | 0.26.6 | MIT OR Apache-2.0 | new | needs `tokio` (already locked) |
| `rcgen` (dev-dependency only) | 0.14.10 | MIT OR Apache-2.0 | new | `default-features = false`, `pem`, `crypto`, `aws_lc_rs` |
| `rustls-webpki` | 0.103.17 (ADR 0009 observed .16) | ISC | new | resolved by the prototype |
| `rustls-pki-types` | 1.16.0 (ADR 0009 observed 1.15.1) | MIT OR Apache-2.0 | new | |
| `untrusted` 0.9.0 (a second, lock-only 0.7.1 is added: see the lock-only row and the history), `subtle` 2.6.1, `zeroize` 1.9.2, `once_cell` 1.21.4 | | ISC; BSD-3-Clause; Apache-2.0 OR MIT; MIT OR Apache-2.0 | **already in `Cargo.lock` at these versions** | |
| `cmake` 0.1.58, `dunce` 1.0.5, `fs_extra` 1.3.0, `jobserver` 0.1.35 | | MIT OR Apache-2.0; CC0-1.0 OR MIT-0 OR Apache-2.0; MIT; MIT OR Apache-2.0 | new (build-dependencies of `aws-lc-sys`) | the `cmake` *crate* compiles but no `cmake` program is run |
| `rcgen`'s `pem` 4.0.0, `time` 0.3.55 (`deranged`, `num-conv`, `powerfmt`, `time-core`), `yasna` 0.6.0 | | MIT; MIT OR Apache-2.0; MIT OR Apache-2.0 | new | dev-only (through `rcgen`) |
| **lock-only crates** (resolved into `Cargo.lock` by `rcgen`'s and `time`'s optional dependencies, **not compiled**), **new by name in the current lock** (re-verified against `Cargo.lock` of origin/main merged at `2720491`): `x509-parser` 0.18.1, `asn1-rs` 0.7.2 (+ `asn1-rs-derive` 0.6.0, `asn1-rs-impl` 0.2.0), `der-parser` 10.0.0, `nom` 7.1.3, `oid-registry` 0.8.1, `rusticata-macros` 4.1.0, `num-bigint` 0.4.8, `num-integer` 0.1.47, `minimal-lexical` 0.2.1, `time-macros` 0.2.32 | | not read individually (the `cargo deny` licence check passed over the whole prototype lock file) | new in `Cargo.lock` only | **already in the current lock:** `data-encoding` 2.11.1 (same version, #491), and by name `bit-vec` (lock 0.10.2, prototype 0.9.1), `synstructure` (lock 0.14.0, prototype 0.13.2), `untrusted` (lock 0.9.0, prototype 0.7.1): **#497 recorded the actual `Cargo.lock` diff: a second version of each is added** (`untrusted` 0.7.1, `bit-vec` 0.9.1, `synstructure` 0.13.2), and each is **lock-only**: reachable only through optional dependencies that no enabled feature selects (`cargo tree -i untrusted@0.7.1`, `-i bit-vec@0.9.1` and `-i synstructure@0.13.2` over the workspace with `--all-features` print nothing), so none is compiled. Owner action 5 covers them as part of `rcgen` and `aws-lc-rs`; #497 has **no unlisted entry** |
| `cc`, `find-msvc-tools` | the prototype resolved 1.12.0 and 0.1.16 (it had no lock file) | MIT OR Apache-2.0 | **already in the current `Cargo.lock`** (`cc` 1.11.3, `find-msvc-tools` 0.1.15): **no bump** | the current lock satisfies `aws-lc-sys`'s build dependency range (checked by `cargo` resolution in #497) |
| `rustls-post-quantum` | 0.2.4 (for 0.23); 0.3.0-dev.2 (for 0.24-dev) | Apache-2.0 OR ISC OR MIT | not adopted | |

- **Crates the `aws_lc_rs` choice adds over the `ring` choice** (the same prototype with `ring` features): `aws-lc-rs`,
  `aws-lc-sys`, `cmake`, `dunce`, `fs_extra`, `jobserver` (6 crates, all new in the current lock; the `ring` tree has 31 unique entries, the `aws_lc_rs`
  tree 36).
- **`cargo deny check`** (copy of `deny.toml`, `all-features = true`, both providers in one graph): **`advisories ok, bans ok,
  licenses ok, sources ok`**; with only the `aws` feature or only the `ringp` feature: the same. Warnings: `getrandom` has two
  versions; two licence exceptions of `deny.toml` (`xxhash-rust`, `base16`, ADR 0010) unused in the prototype. **No new licence
  and no `deny.toml` exception is needed.**
- **System AWS-LC detection (R4).** `aws-lc-sys` 0.47.0's `build.rs` (`builder/main.rs`, `builder/system_detect.rs`, read) links a
  **system** AWS-LC instead of building the vendored source when one is found, unless `AWS_LC_SYS_USE_SYSTEM=0`. Detection order:
  `AWS_LC_SYS_SYSTEM_DIR` (explicit); `OPENSSL_DIR`; `OPENSSL_INCLUDE_DIR` and `OPENSSL_LIB_DIR` (each also with a `_<target>`
  suffix); then pkg-config modules `openssl`, `aws-lc`, `libcrypto`, `libcrypto-awslc`. A candidate is probed and an unsuitable one
  falls through to the source build. Observed in the prototype: `AWS_LC_SYS_USE_SYSTEM=0` builds (40.5 s) and, with
  `AWS_LC_SYS_SYSTEM_DIR` also set, the build **fails** ("AWS_LC_SYS_SYSTEM_DIR is set but AWS_LC_SYS_USE_SYSTEM=0 forbids a
  system install"). Whether detection found anything on this host in the unpinned build: **not observed**.
  **The variable has a target-suffixed form that wins over the plain one** (`builder/main.rs:205-211`: `optional_env_crate_target`
  reads `AWS_LC_SYS_USE_SYSTEM_<target>`, with `-` written `_`, **before** `AWS_LC_SYS_USE_SYSTEM`), so a developer or CI
  environment that exports `AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu=1` would defeat a pin that sets only the plain name.
  **Pin (decided):** #497 sets, in `.cargo/config.toml` `[env]` with `force = true`, **both** `AWS_LC_SYS_USE_SYSTEM = "0"` and
  `AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu = "0"` (and one suffixed entry per further target the project releases for;
  the Docker builder image is `x86_64` Linux, and no other release target is named in the repository, not observed otherwise), and
  `ENV` for the same names in the Docker builder stage. **What this does and does not guarantee, stated honestly:** the values are
  *forced* for the plain and the target-suffixed names; it is **not effective when cargo runs from outside the repository** (its
  `.cargo/config.toml` is then not loaded); **a cargo `links` override (`[target.<triple>.aws_lc_0_47_0]` in a user or parent
  `config.toml`) replaces the build script entirely, so `[env]` forcing does not apply to it** (the `links` key of `aws-lc-sys`
  0.47.0 is `aws_lc_0_47_0`); **the Docker `ENV` is what covers release builds**, and #497's vendored-build output check is what
  catches an override in CI. #497 adds a tooling check that the
  `aws-lc-sys` build output shows the **vendored** build (a `cargo build -vv` of the TLS crate shows the `cc` builder compiling
  `aws-lc/crypto/...` sources and no system library link line; the exact log line is recorded by #497), and a tooling test that
  both files carry the names.
- **History of this section:** 2026-12-04, #497 round 2: the second versions of `untrusted`, `bit-vec` and `synstructure` are recorded as lock-only (above); the claim that CI exercises the Dockerfile build is withdrawn (no such job exists; the controller records the builder-stage build in the PR of #497).
- **Advisory history** (cached database, titles only; scope: every entry for these crates, as listed by the database on that date): `aws-lc-sys` RUSTSEC-2026-0044 to -0048 (March 2026: X.509 name
  constraints bypass, AES-CCM timing, `PKCS7_verify` bypasses, CRL scope), all patched in 0.38 or 0.39 (0.47.0 is newer);
  `aws-lc-fips-sys` two more; `aws-lc-rs`: none. `rustls`: RUSTSEC-2024-0336 (`complete_io` infinite loop, patched 0.23.5), RUSTSEC-2024-0399
  (`Acceptor::accept` panic, patched 0.23.18), RUSTSEC-2026-0285, -0346, -0347, -0348, **-0349** (patched in 0.23.45 or 0.23.46);
  `rustls-webpki`: RUSTSEC-2023-0053 (CPU denial of service in path building, patched 0.101.4), 2026-0049, -0098, -0099, -0104,
  -0382 (patched by 0.103.16). `ring`: 2025-0007 (withdrawn),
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
5. **HelloRetryRequest pin (#499):** a client that lists `X25519MLKEM768` first but sends **only an X25519 share** (a custom
   `ClientSessionStore::kx_hint` returning `X25519`, as in Appendix A `adv.rs`) completes against the real listener and its
   negotiated group is the **hybrid**: ending on the hybrid after sending only an X25519 share is the proof that a retry happened,
   and it is the assertion that fails the gate if a later rustls stops doing it. The flight count (three client flights) is an
   **extra** assertion only, not the sole proof. The control (a client listing `X25519` first) ends on `X25519`.
6. **Source scan and bans (#497):** the scan of Decision 3 with its self-test; the adversary's bans matrix (scratchpad
   `pq-adv/ws2`: **six forbidden dependency shapes and one allowed dependent**) is the mutation check, so each forbidden shape
   fails `cargo deny check bans` and the allowed dependent passes.
7. **No `ring` for rustls (#497):** the `cargo tree -e features` step of Decision 1.
8. **Build pin (#497):** a tooling test that `.cargo/config.toml` `[env]` (with `force = true`) and the Docker builder stage both set
   `AWS_LC_SYS_USE_SYSTEM` **and** `AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu` to `0`, plus the check that the `aws-lc-sys`
   build output shows the vendored build (section 7; #497 item 7).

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

**M2b. The client lists the hybrid FIRST but sends only an `X25519` share** (`kx_groups = [X25519MLKEM768, X25519, secp256r1,
secp384r1]` and a `ClientSessionStore` whose `kx_hint` returns `X25519`: the adversary's reproduction, `adv.rs` of Appendix A,
re-run here; rustls 0.23.46 **and** 0.23.48 give the same rows):

| server | result | group | flights | HRR |
|---|---|---|---|---|
| the policy list | OK | **`X25519MLKEM768`** | **3** | **yes** |
| the provider default list | OK | **`X25519MLKEM768`** | 3 | yes |
| classical only (`X25519, secp256r1, secp384r1`) | OK | `X25519` | 2 | no (nothing to upgrade to) |
| (control) policy list, client `[X25519, hybrid]` | OK | `X25519` | 2 | no |

Reading (**this replaces round 1's reading, which was wrong**): the server takes the first group of the client's list that it
supports and sends a HelloRetryRequest when that group has no key share. A client that lists the hybrid first is therefore
**upgraded** even if it sent only an X25519 share; a client that lists `X25519` first stays classical. The detector works (both
positive controls). Our server is not the server-side face of RUSTSEC-2026-0349.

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
| `{ crate = "tokio-rustls", wrappers = ["wardenlens-tls"] }` | **not run** (same mechanism); #497 runs it |

**M6. Build (this host).** `aws-lc-sys` 0.47.0 built with gcc 15.2.0 and **no `cmake`, `nasm` or `go`** installed (`which` finds only
`gcc`, `cc` and `perl`): the build selected the `cc` builder (the objects are under `build/aws-lc-sys/.../out`). Cold build of
the whole `aws_lc_rs` prototype 40.3 s wall (89.9 s CPU, 4 cores); `aws-lc-sys` alone 37.9 s wall (82.8 s CPU); the whole `ring`
prototype 21.6 s wall (40.1 s CPU). Build directory size with the `aws` binary: 99 MiB. With `AWS_LC_SYS_USE_SYSTEM=0` the
build also succeeds (40.5 s); with it and `AWS_LC_SYS_SYSTEM_DIR` both set it fails by design (section 7, "System AWS-LC
detection"). Whether the unpinned build searched for and rejected a system library: not observed.

**M7. Builder image (ADR 0003, `docker/Dockerfile` stage `builder`, `rust:1.100.0-slim-bookworm`): not measured in the builder
image.** Agents never run docker, so the row cannot be measured in this spike; the controller's ruling on #496 (comment of
2026-12-04, 09:39 UTC) **defers it to #497**, which must build `aws-lc-sys` in the builder stage (no CI job builds the Dockerfile: the controller runs the build and records it in the PR of #497) as an acceptance
criterion. The Dockerfile's own comment says only that gcc and libc headers come with the slim image;
whether `aws-lc-sys` builds with that gcc (Debian 12's, not this host's 15.2) is **not observed**.

**M8. Alternatives.** `ring` provider `kx_groups`: `X25519, secp256r1, secp384r1`, no hybrid. `ring` 0.17.14: no ML-KEM text in its
source. `ml-kem` 0.2.3 (RustCrypto): "never been independently audited" (README), KEM only. `rustls-post-quantum` 0.2.4: re-exports
the two rustls groups, adds experimental ML-DSA only. rustls 0.24.0-dev.3 (cached): not built, not evaluated.

## Consequences

- Easier: post-quantum key exchange for every browser that offers `X25519MLKEM768` with no configuration; one place (`wardenlens-tls`)
  where any TLS policy is decided and one gate rule that keeps it so; the unmeasured default group order stops being an input.
- Harder: a C and assembly crypto library in the build (about 38 s and 2 MB in the binary, a long licence expression, an advisory
  history that the gate must keep watching), two crypto libraries until A2, a builder-image step #497 must prove, and a crate
  whose public API must wrap every rustls type (opaque acceptor, connector and config handle).
- Must now be done: amend ADR 0009 (done here: the back-reference and strikes) and ADR 0004 section 8 (done here); the
  Downstream edits.

## Owner actions

None of these crates is added by this ADR. Each needed the owner's recorded approval (SEC-8) and the date. The owner approved all rows on 2026-12-04 (recorded on #496), so the status is **accepted**:

| # | approval needed | what | recorded |
|---|---|---|---|
| 1 | new crate `aws-lc-rs` 1.19.0 and `aws-lc-sys` 0.47.0 (a C/asm library; composite licence in section 7, all components allowed by `deny.toml`; no exception) | provider | approved 2026-12-04 (#496) |
| 2 | new build-dependencies of `aws-lc-sys`: `cmake` 0.1.58, `dunce` 1.0.5, `fs_extra` 1.3.0, `jobserver` 0.1.35 | build only | approved 2026-12-04 (#496) |
| 3 | `rustls` 0.23.x (>= 0.23.46) with `aws_lc_rs`, `std`, `tls12`; `rustls-webpki` 0.103.17; `rustls-pki-types` 1.16.0 (`untrusted`, `subtle`, `zeroize` are already locked) (replaces the `ring` feature set of ADR 0009 Owner action 1) | TLS | approved 2026-12-04 (#496) |
| 4 | `tokio-rustls` 0.26.6, `default-features = false`, `tls12` (only `wardenlens-tls` depends on it) | accept loop (#295) | approved 2026-12-04 (#496) |
| 5 | `rcgen` 0.14.10, **dev-dependency only**, `default-features = false`, `pem`, `crypto`, `aws_lc_rs`; with `pem` 4.0.0, `time` 0.3.55 and its four helper crates, `yasna` 0.6.0 | test certificates | approved 2026-12-04 (#496) |
| 6 | `cc` 1.12.0 and `find-msvc-tools` 0.1.16 (version bump of locked crates) | build | approved 2026-12-04 (#496); **not needed at the current lock** (`cc` 1.11.3 and `find-msvc-tools` 0.1.15 stay); the approval is retained if a later lock bump needs it |
| 7 | **`deny.toml` changes**, made by #497: the three `[bans]` entries of Decision 3 (no licence exception) | policy | approved 2026-12-04 (#496) |
| 8 | **Decisions**: option A (and the A2 follow-up), no pure or P-256 hybrid group, no `api.tls_require_pq`, TLS 1.2 on the client only when ADR 0012 asks | | approved 2026-12-04 (#496) |
| 9 | **`rustls-post-quantum`**: not adopted (no approval requested) | | n/a |

`ring` is already approved (ADR 0009) and stays for HMAC until A2. The owner's approval of rows 1 to 8 is the comment on #496 of
2026-12-04, 07:54 UTC. Rows 4 and 5 are read with the exact lists of Decision 1; the lock-only crates of section 7 belong to
row 5. Rulings R1 to R6 of the controller (opaque-types enforcement, dependents, the build pin, the builder-image deferral, and R6:
the health probe pins the certificate; R3's non-verifying probe is withdrawn) are decisions of this ADR on top of the approved crate set and add no crate.

## Downstream

Ticket edits to mirror (the controller applies them; none is applied by this ADR). **Exact criteria each ticket gains:**

- **#497 (`wardenlens-tls`)**
  1. The crate is `wardenlens-tls`; it depends on no workspace crate, creates no sockets and does no file I/O; **no rustls or
     tokio-rustls type in any `pub` signature, no re-export** (acceptor, connector and config handle are newtypes over any
     `AsyncRead + AsyncWrite + Unpin` stream; `pinned_probe_connector(expected_leaf)` with an opaque leaf type). A **`testing`
     feature** with exactly these helpers: an X25519-only client and a secp256r1-only client; a pure-`MLKEM768` client; the
     hybrid-first client with an X25519-only share and a custom `kx_hint`, with a flight counter (obligation 8.5); a TLS 1.2-only
     client; a leaf-as-trust-anchor client; a wrong-name client. #499 and #295 may extend it. **Check:** `cargo tree -e features
     -p wardenlens-cli --edges normal` shows no `wardenlens-tls/testing`.
  2. Feature lists exactly as Decision 1; `Cargo.lock` gains the crates of Owner actions 1 to 5 (6 is not needed at the current
     lock) and the lock-only crates of section 7, and nothing else.
  3. `deny.toml` `[bans]` gains the three entries of Decision 3; the gate output shows them; the bans matrix of obligation 8.6 is
     the mutation check.
  4. The source scan `tests/no_rustls_outside.rs` over every `*.rs` under `crates/` except `crates/wardenlens-tls`, with its
     seeded-tree self-test; and the public-API check of Decision 3 layer 3 (its limit documented).
  5. Table test of the four-group list and its order; `max_early_data_size` 0 explicit and tested; one `debug` log field with the
     negotiated group (never a key, SEC-6).
  6. `pinned_probe_connector`, TLS 1.3 only, and its tests (Decision 4a, obligations 1 to 5): accepts the configured leaf, refuses
     another leaf with the same name, **refuses the configured leaf presented with a different private key** (`BadSignature`;
     the adversary's `pq-adv/r6/src/main.rs` reproduction, through an impostor-server helper of the `testing` feature),
     refuses on an unreadable file (wrong owner, symlink, over the size cap).
  7. No-`ring` feature check (`cargo tree -e features`, Decision 1) and the build pin: `.cargo/config.toml` `[env]` with `force =
     true` for `AWS_LC_SYS_USE_SYSTEM` **and** `AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu`, the same names as `ENV` in the Docker
     builder stage, a tooling test of both files, and a check that the `aws-lc-sys` build output shows the vendored build.
  8. **Build `aws-lc-sys` in the ADR 0003 builder stage** (there is no CI Dockerfile job: the controller runs the build and records the result in the PR of #497) and record the result: the deferred
     "builder image" row (controller ruling on #496, 2026-12-04; M7).
  9. The PR body records `cargo info` and `cargo deny` output for each new crate (SEC-8).
- **#498 (client)**: same provider and list through the opaque connector; explicit root store; TLS 1.2 optional per ADR 0012; an
  empty root store is a typed error; may wait for #278; the same source-scan and ban rules (no rustls named in the vendor crate).
- **#499 (end-to-end)**: clients built through `wardenlens-tls`'s `testing` feature (`cli` must not name rustls: the scan fails it);
  the mutation run of Decision 8.2; **the HelloRetryRequest pin of Decision 8.5** (the hybrid after an X25519-only share is the
  proof; the flight count is extra); the permit-release check of 8.1.
- **#295 (TLS listener)**
  1. Provider is **`aws_lc_rs`, not `ring`**; the config and the acceptor come from #497; `cli/Cargo.toml` names neither `rustls`
     nor `tokio-rustls` (the bans and the scan fail it); `rcgen` (dev-dependency, Decision 1) generates test certificates.
  2. The "do NOT add the ADR 0009 aws-lc ban" note is permanent; the criterion "`deny.toml` `[bans]` denies `aws-lc-rs` and
     `aws-lc-sys`" of ADR 0009's table is **removed** (struck through in ADR 0009 by this ADR).
  3. **Re-observe the ADR 0009 M2 facts with `aws_lc_rs`** and add them as tests: SEC1 `EC PRIVATE KEY` loads, `keys_match` succeeds
     for the pair and detects a mismatch, a TLS 1.2-only client is refused, ALPN `h2` and `http/1.1`, a name not in the SAN is
     refused, an IP SAN is accepted, a leaf used as the trust anchor is refused (`UnknownIssuer`).
  4. **The health probe pins the certificate** (Decision 4a): `wardenlens health` (run as the service user) reads `api.tls_cert_file`
     through the section 8.3 loader, builds `pinned_probe_connector` (TLS 1.3 only) from its leaf and passes the stream in; tests:
     accepts the configured leaf; refuses a different leaf with the same name; **refuses a server presenting the configured leaf with
     a different private key (`BadSignature`)**; refuses when the file is unreadable, has the wrong owner, is a symlink or is over the
     size cap; works against a specific-address bind (`127.0.0.2`); the failure message names "pinned leaf mismatch"; the compose
     healthcheck interval x retries exceeds 60 s (the section 8.6 reload poll; after a rotation the probe fails until the server
     reloads). `Blocked by` keeps #496 and #497.
- **#278 (ADR 0012, outbound client):** the vendor adapter crate(s) may depend on `wardenlens-tls` and use its connector; same
  provider and list; classical fallback allowed; certificate verification is never disabled; a pinned camera certificate is a
  verifier mode **inside `wardenlens-tls`**, not code in a vendor crate; `rustls` >= 0.23.46 (RUSTSEC-2026-0349).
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
aws = ["rustls/aws_lc_rs", "rustls/prefer-post-quantum", "rcgen/aws_lc_rs", "tokio-rustls/tls12"]
ringp = ["rustls/ring", "rcgen/ring", "tokio-rustls/tls12"]

[[bin]]
name = "aws"
path = "src/bin/aws.rs"
required-features = ["aws"]

[[bin]]
name = "ringp"
path = "src/bin/ringp.rs"
required-features = ["ringp"]

[[bin]]
name = "adv"
path = "src/bin/adv.rs"
required-features = ["aws"]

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

`src/bin/adv.rs` (the adversary's HelloRetryRequest reproduction, run again here; its `[[bin]]` entry is in the `Cargo.toml` above):
```rust
#[path = "../common.rs"]
mod common;
use rustls::client::{ClientSessionMemoryCache, ClientSessionStore};
use rustls::client::Tls13ClientSessionValue;
use rustls::client::Tls12ClientSessionValue;
use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, NamedGroup, RootCertStore};
use std::sync::Arc;

/// A session store that always predicts X25519 (as RUSTSEC-2026-0349's poisoned hint, or a
/// key-share-predicting client), otherwise a normal memory cache.
#[derive(Debug)]
struct PredictX25519(ClientSessionMemoryCache);
impl ClientSessionStore for PredictX25519 {
    fn set_kx_hint(&self, n: ServerName<'static>, g: NamedGroup) { self.0.set_kx_hint(n, g) }
    fn kx_hint(&self, _: &ServerName<'_>) -> Option<NamedGroup> { Some(NamedGroup::X25519) }
    fn set_tls12_session(&self, n: ServerName<'static>, v: Tls12ClientSessionValue) { self.0.set_tls12_session(n, v) }
    fn tls12_session(&self, n: &ServerName<'_>) -> Option<Tls12ClientSessionValue> { self.0.tls12_session(n) }
    fn remove_tls12_session(&self, n: &ServerName<'static>) { self.0.remove_tls12_session(n) }
    fn insert_tls13_ticket(&self, n: ServerName<'static>, v: Tls13ClientSessionValue) { self.0.insert_tls13_ticket(n, v) }
    fn take_tls13_ticket(&self, n: &ServerName<'static>) -> Option<Tls13ClientSessionValue> { self.0.take_tls13_ticket(n) }
}

fn with_groups(groups: &[&'static dyn SupportedKxGroup]) -> Arc<CryptoProvider> {
    let mut p = aws_lc_rs::default_provider();
    p.kx_groups = groups.to_vec();
    Arc::new(p)
}

fn predicting_client(pki: &common::Pki, p: Arc<CryptoProvider>) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(pki.root.clone()).unwrap();
    let mut c = ClientConfig::builder_with_provider(p)
        .with_protocol_versions(&[&rustls::version::TLS13]).unwrap()
        .with_root_certificates(roots).with_no_client_auth();
    c.resumption = rustls::client::Resumption::store(Arc::new(PredictX25519(ClientSessionMemoryCache::new(8))));
    Arc::new(c)
}

fn main() {
    let pki = common::make_pki();
    let def = Arc::new(aws_lc_rs::default_provider());
    println!("default kx_groups: {:?}", def.kx_groups.iter().map(|g| g.name()).collect::<Vec<_>>());
    let policy = with_groups(&[kx_group::X25519MLKEM768, kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1]);
    let pserver = common::server_config(&pki, policy.clone());
    let classical = with_groups(&[kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1]);
    let cserver = common::server_config(&pki, classical.clone());

    // ATTACK 1: client lists the hybrid FIRST in supported_groups but sends only an X25519 share.
    common::show("A1 policy server; client [hybrid, X25519, ...] with X25519-only share",
        common::handshake(predicting_client(&pki, policy.clone()), pserver.clone()));
    common::show("A1b default server; client [hybrid, X25519, ...] with X25519-only share",
        common::handshake(predicting_client(&pki, policy.clone()), common::server_config(&pki, def.clone())));
    common::show("A1c classical server; client [hybrid, X25519,...] with X25519-only share",
        common::handshake(predicting_client(&pki, policy.clone()), cserver.clone()));
    // control: X25519 listed first
    let xh = with_groups(&[kx_group::X25519, kx_group::X25519MLKEM768]);
    common::show("A1 control policy server; client [X25519, hybrid]",
        common::handshake(common::client_config(&pki, xh.clone()), pserver.clone()));
    // ATTACK 2: default client vs classical server (M3)
    common::show("A2 default client vs classical server", common::handshake(common::client_config(&pki, def.clone()), cserver.clone()));
    // ATTACK 3: policy client vs classical server
    common::show("A3 policy client vs classical server", common::handshake(common::client_config(&pki, policy.clone()), cserver.clone()));
    // ATTACK 4: resumption with policy both sides; and resumption of a session whose first handshake was classical
    println!("A4 policy resumption: {}", common::resumption(common::client_config(&pki, policy.clone()), pserver.clone()));
    // ATTACK 5: P-256 client listing secp256r1 first then hybrid
    let ph = with_groups(&[kx_group::SECP256R1, kx_group::X25519MLKEM768]);
    common::show("A5 policy server; client [secp256r1, hybrid]", common::handshake(common::client_config(&pki, ph), pserver.clone()));
    // ATTACK 6: client offers secp256r1MLKEM768 only (not in policy)
    let p256h = with_groups(&[kx_group::SECP256R1MLKEM768]);
    common::show("A6 policy server; client secp256r1MLKEM768 only", common::handshake(common::client_config(&pki, p256h), pserver.clone()));
    println!("policy server max_early_data_size = {}", pserver.max_early_data_size);
}
```

Output of `adv`, rows A1 (rustls 0.23.46):
```
A1 policy server; client [hybrid, X25519, ...] with X25519-only share: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=3 hrr=true
A1b default server; client [hybrid, X25519, ...] with X25519-only share: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=3 hrr=true
A1c classical server; client [hybrid, X25519,...] with X25519-only share: OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=2 hrr=false
A1 control policy server; client [X25519, hybrid]: OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=2 hrr=false
```
and at rustls 0.23.48 (identical rows):
```
A1 policy server; client [hybrid, X25519, ...] with X25519-only share: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=3 hrr=true
A1b default server; client [hybrid, X25519, ...] with X25519-only share: OK version=Some("TLSv1_3") client_group=Some("X25519MLKEM768") server_group=Some("X25519MLKEM768") client_flights=3 hrr=true
A1c classical server; client [hybrid, X25519,...] with X25519-only share: OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=2 hrr=false
A1 control policy server; client [X25519, hybrid]: OK version=Some("TLSv1_3") client_group=Some("X25519") server_group=Some("X25519") client_flights=2 hrr=false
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
