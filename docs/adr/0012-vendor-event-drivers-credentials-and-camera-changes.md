# 0012. Vendor event drivers, vendor accounts and camera changes

- Status: proposed
- Date: 2026-12-05
- Ticket: #278 (epic #17)
- Number: `docs/adr/0012-*` did not exist on `origin/main` at `855b8ee` (0013 is #279, 0014 is #345 and 0015 is #372, all not yet
  merged; 0016 is merged), so the ticket's number is used.
- Amends:
  - **ADR 0002 section 4** ("Do not use the cloud-password API"; "do not store the cloud password"): owner ruling 2026-11-28 and
    decision D3 override it. A vendor cloud account the user opts into is allowed (section 7 here). Section 2 of ADR 0002 ("Enable the
    HTTP API only through the approve/revert flow") is made exact by section 9 here.
  - **ADR 0006 section 10** ("Access"): the service may now **write** vault entries, but only the `vendor:` id family of section 7
    here, through one admin-only route. The CLI rules of ADR 0006 are unchanged.
  - **ADR 0004 section 8** (crate map): the adapter crates `baichuan`, `dahua` and `tapo` (ADR 0007 section 2 already names the first
    two) and their dependency edges (section 1 here).
  - **ADR 0002 section 2, Decision ("Do not link neolink (AGPL); use it as protocol reference") and risk 8**: the "protocol reference"
    wording is **withdrawn**. The Baichuan code is **clean-room** (section 5.1 here): neolink's source is not read. Done in ADR 0002's
    back-reference and in its Decision line.
  - **ADR 0016 section 4** (outbound clients): for **one** connector only, the camera **enrolment** connector (section 6), which accepts any
    end-entity certificate but still verifies the handshake signature against the leaf it shows. ADR 0016 section 4a (the pinned probe) is
    unchanged, and the pinned connector keeps its TLS 1.3 only rule unless a recorded measurement says otherwise (section 6.2).
- Fills in, does not amend: ADR 0009 section 6.2 (the row "camera-change and vendor-account routes (ADR 0012)": section 10 here
  lists them); ADR 0016 sections 4 and 5 (the first outbound TLS client; new inventory rows 24 to 30, section 4 here).
- Defers to: ADR 0013 (#279, restreaming: **not merged**; open risk 11), ADR 0014 (operating modes and the egress connector port, spike #345, **not merged**: section 8 states what this ADR
  needs from it and nothing more).

Examples use camera ids such as `cam-a`, TEST-NET-1 `192.0.2.x`, `*.invalid` and made-up secrets (ARCH-7). No camera model, address or
credential of the owner's site appears. "Vendor" and "model" below are catalogue facts (ADR 0002, `cameras/`), which are public;
the code selects behaviour by **protocol kind**, never by a vendor or model string.

## Owner rulings reflected exactly

| ruling (2026-11-28 unless dated) | where |
|---|---|
| Vendor cloud accounts are allowed, for **any** vendor the user opts into. A generic vendor-account model: **per vendor and per camera, explicit opt-in, credentials in the vault, the purpose of each use recorded**, so a new cloud-backed driver needs **no new storage and no new UI**. Amends ADR 0002 section 4. | section 7 (tables, grants, uses, descriptor-driven UI); open question: none |
| Tapo cloud credentials are stored **only in the vault** (decision D3 of the plan: "the UI has a form for the Tapo cloud credentials (stored encrypted)"). | section 7.2 (`vendor:tapo:<label>:credential`); the value never leaves the vault except to the driver in process |
| Decision D4: the Reolink HTTP API is enabled **from the UI**, "in general Wardenlens configures cameras for maximum capability, with approval and revert". | section 9 |
| Plan rules: production applies camera changes only after approval in the UI; staging never changes cameras unless one is explicitly lent; each change is logged with before/after and can be reverted. | sections 9.1 and 11 (`cameras.allow_changes`, `cameras.lent`) |
| 2026-11-29 (epic #343, ticket comment): vendor cloud accounts are available **only in mode `full`**, and **every vendor-cloud connection goes through the egress connector port** (ADR 0014, #345). | section 8 |
| ADR 0016 (accepted 2026-12-04) governs crypto and TLS: provider `aws_lc_rs`, `wardenlens-tls` the only crate that names rustls, a pinned camera certificate is a verifier mode **inside `wardenlens-tls`**, `rustls` >= 0.23.46, no verification ever disabled. | sections 4 and 6 |
| neolink is AGPL-3.0: clean-room only. | section 5.1 |

## Context

Epic #17 needs more from three camera families than ONVIF gives (ADR 0002 sections 2 to 4, capability matrix): Baichuan push events
and a way to enable the Reolink HTTP API, the Dahua CGI event long-poll, and the Tapo local API for settings, which needs the
TP-Link cloud account's password (the Camera Account is not enough; community-sourced and **not verified** by ADR 0002). The questions
the ticket asks: crate placement; the protocol subsets and the cryptography each needs and which audited crates provide it (SEC-7);
how a driver is chosen per camera without site facts (ARCH-7); where vendor credentials live and how a new cloud-backed driver
reuses the model; and how a camera write is proposed, approved, applied, journalled and reverted.

Forces: cameras are cheap SoCs with few concurrent sessions (ADR 0002 section 1, risk 4); every device reply is untrusted input
(SEC-2); the core stays pure (ARCH-1); the workspace forbids `unsafe` and panics; a camera write can lock the owner out of the
camera; and the owner wants any future vendor cloud-backed driver to be a driver, not a feature.

## Options

### Q1. Crate placement

1. **One crate per vendor protocol** (`wardenlens-baichuan`, `wardenlens-dahua`, `wardenlens-tapo`), each depending on core only
   (plus `wardenlens-tls` for `tapo` and the crypto crates of section 4), implementing core's `SignalSource` (ADR 0007) and, where a
   camera can be changed, core's `CameraConfigurator`. A crash-prone parser or a licence issue stays in one crate, and each crate is
   testable with a fake peer. **Chosen.**
2. One `wardenlens-vendors` crate with a module per vendor: one dependency edge for `cli`, but every vendor's crypto and parser
   dependency reaches every build, `tls` would be a dependency of all of it, and ADR 0007 already fixed separate `baichuan` and
   `dahua` crates. **Rejected.**
3. Bridge to existing tools (neolink, pytapo) as child processes. **Rejected**: neolink is AGPL-3.0 (ADR 0002 risk 8); pytapo needs
   a Python runtime in a distroless image; credentials would cross a process boundary (ADR 0006 section 10 forbids credentials on argv
   and the spike-only environment exception does not extend to the product).
4. The ticket's crate name `wardenlens-reolink`: **renamed `wardenlens-baichuan`**, the name ADR 0007 section 2 and its downstream
   table already use. The crate is named for the protocol it speaks; the catalogue's `ProtocolKind::Baichuan` is its key.

### Q2. Crypto implementation (SEC-7)

| option | verdict |
|---|---|
| A. **`aws-lc-rs` 1.19.0 (already locked, owner-approved 2026-12-04 by ADR 0016) for AES-CFB, AES-CBC, SHA-1 and SHA-256, plus `md-5` 0.10.6 (already locked) for MD5** | **chosen**: zero new crates in `Cargo.lock`; one crypto library (ADR 0016 A2 direction); known-answer tests pass (M1) |
| B. RustCrypto `aes` 0.8.4 + `cfb-mode` 0.8.2 (+ `cbc`), `sha2`, `sha1`, `md-5` (the ticket's first choice) | rejected: `aes` and `cfb-mode` and their `cipher` 0.4 line are not in `Cargo.lock` (the lock has `cipher` 0.5.2), so 4 or more new crates for what the approved library does; `cbc` was **not found** in the offline registry cache (not observed). Kept as the fall-back if `aws-lc-rs` cannot do a mode a camera uses |
| C. `rsa` (RustCrypto) for an RSA-1024 handshake | **not needed and not approved**: see 4.3 and open risk 4 |
| D. `ring` | rejected: stays only for HMAC until ADR 0016 A2; no CFB |

### Q3. How a cloud-backed vendor is modelled

1. **A generic account and grant model, with the driver's capabilities declared in a static descriptor that the UI renders**
   (section 7). **Chosen** (owner ruling).
2. One bespoke settings table and form per vendor (the plan's first sketch: "Settings, Vendor accounts, Tapo"). Rejected: it is what
   the ruling forbids.

### Q4. Camera writes

1. **A journalled, state-machine-driven change with proposal, approval, apply, read-back verification and revert, refused unless
   configured on** (section 9). **Chosen.**
2. A direct "set" endpoint that writes and logs. Rejected: no before snapshot to revert, no approval, no stale check.
3. Applying changes at start-up from a config file ("desired state"). Rejected: an unattended write to a camera is the thing the plan
   rules out.

## Decision

### 1. Crates and edges (amends ADR 0004 section 8)

| crate | responsibility | depends on (workspace) | other dependencies (crates already in `Cargo.lock`) |
|---|---|---|---|
| `baichuan` | Baichuan client: login, subscribe, push parse (`SignalSource`), service-port read and write (`CameraConfigurator`); written clean-room (5.1) | core | `aws-lc-rs`, `md-5`, `quick-xml`, `tokio`, `bytes`, `getrandom` |
| `dahua` | CGI `eventManager` long-poll with HTTP Digest (`SignalSource`); `configManager` reads (no writes in this ADR) | core | `aws-lc-rs`, `md-5`, `hyper`, `hyper-util`, `http-body-util`, `tokio`, `getrandom` |
| `tapo` | Tapo local API client over HTTPS (`CameraConfigurator`, device-state read); **no event source** (events stay ONVIF PullPoint, ADR 0002 section 4) | core, **`tls`** | `aws-lc-rs`, `md-5`, `hyper`, `hyper-util`, `http-body-util`, `serde_json`, `tokio` |
| `cli` | composition: the driver registry (3.2), the `VendorAccountStore`, `VendorCredentials` and `ChangeJournal` implementations over vault and index, the mode check (8) | all | |

- ADR 0004's rule "adapters never depend on each other" holds: the three crates depend on neither each other nor `onvif`. `onvif`
  stays the owner of the PullPoint source. Only `tapo` depends on `tls`; `dahua` and `baichuan` speak plain TCP on the LAN as the
  cameras do (ADR 0016 section 5 item 21 is the recorded residual).
- No vendor crate names `rustls` or `tokio_rustls`; the source scan and `deny.toml` bans of ADR 0016 section 3 cover them with no
  change (each new crate is under `crates/`, so the scan already walks it).
- `api` depends on none of them (ADR 0004 rule). It sees ports and descriptors in core only.

### 2. Ports and types in core (pure, no I/O)

New core modules `camera::change` and `vendor`. Names are the implementing tasks'; the **shape and the invariants** are fixed here.

```rust
// camera::change
pub enum DriverKind { Baichuan = 1, Dahua = 2, Tapo = 3 }                  // stable codes; a new driver takes a new code
pub struct ChangeId(NonZeroU64);
pub struct SettingSnapshot { pub value: SettingValue, pub raw: Option<Bytes> } // raw: <= 8 KiB, driver-private, re-parsed before reuse
pub enum Intent { SetServiceEnabled { service: Service, enabled: bool } /* ServicePorts */, SetBool { feature: ConfigFeature, on: bool } }
pub trait CameraConfigurator {                                              // implemented by baichuan, tapo; a generic, never dyn (ARCH-3)
    type Error: std::error::Error;                                          // observed cause, no credential, host or payload (ERR-6, SEC-6)
    fn read(&self, cam: &Camera, f: ConfigFeature) -> impl Future<Output = Result<SettingSnapshot, Self::Error>> + Send;
    fn plan(&self, before: &SettingSnapshot, intent: &Intent) -> Result<SettingSnapshot, Self::Error>;   // pure: the diff is computed without the camera
    fn write(&self, cam: &Camera, f: ConfigFeature, to: &SettingSnapshot) -> impl Future<Output = Result<(), Self::Error>> + Send;
}
pub trait ChangeJournal { /* async: insert_proposed, transition(id, from, to, actor, failure) with compare-and-set on `from`, get, list, resolve_interrupted */ }
```

- `SignalSource`, `SourceItem` and `Arrival` are ADR 0007 section 2's, unchanged. A vendor event driver is one `SignalSource` per
  `(camera, channel)`.
- **`ConfigFeature`** (existing, `catalogue::entry`, today `ServicePorts`) gains variants only when a driver implements them. The
  catalogue's `configurable = [...]` is the **only** thing that makes a feature available for a model (3.3). Each feature has a typed
  value schema: booleans, enumerations and bounded integers, **no free-text string**, so a journalled value cannot hold a secret or a
  host (ADR 0006 section 1 "what stays out of the store").
- `Service` (for `ServicePorts`): `http`, `https`, `rtsp`, `rtmp`, `onvif`. **`baichuan` is not in the set**: a change must never
  touch the channel it is delivered over (ADR 0002 section 2: its `enable` flag is unreliable and a wrong write locks Wardenlens out).
- A `Change`'s pure state machine (9.2) and the **policy check** (9.1) live in core and are table-tested (TEST-9); the drivers and the
  stores are generic parameters of the services that use them.

### 3. How a driver is chosen per camera (ARCH-7)

**3.1 Input.** The camera's `ModelRef` finds one catalogue entry (core `catalogue`); the entry's `[[protocols]]`, `[[events]]` and
`configurable` decide everything. No vendor or model string is compared in code.

**3.2 The pure function** `plan_drivers(entry, built_in) -> DriverPlan` in core (`built_in` is the set of `DriverKind`s this build has):

| input | rule |
|---|---|
| each distinct `EventSource` in `[[events]]` | `Onvif` needs `ProtocolKind::Onvif` and uses the `onvif` crate's PullPoint source; `Baichuan` needs `ProtocolKind::Baichuan` and `DriverKind::Baichuan`; `Cgi` needs `ProtocolKind::DahuaCgi` and `DriverKind::Dahua`. One `SignalSource` per `(camera, channel)` (ADR 0007 section 2) |
| `[[events]]` rows with `status = "advertised"` only | the source is still started, and its signals carry the entry's "unconfirmed" flag in health; they are never relied on for a person/vehicle claim until observed (ADR 0007 section 1, #78) |
| the vendor-native protocol of the entry (exactly one of `baichuan`, `dahua_cgi`, `tapo_https`) | names the **configurator** driver (`Baichuan`, `Dahua`, `Tapo`) for every `configurable` feature of the entry |
| a required protocol missing, or a driver not built | the plan omits it and reports `driver_missing` in health; **never** a guess from the vendor name |
| a model not in the catalogue | no vendor driver; ingest only |
| a camera that is **restreamed, not driven** (ADR 0013, #279: not merged) | `plan_drivers` takes a `restreamed: bool` input and returns **no drivers** for such a camera; ADR 0013 decides what makes a camera restreamed, this ADR only fixes that the input exists and wins over the table above |

**3.3 Catalogue tests (TEST-9, in core; they fail the gate):** (a) every `EventSource` of every entry has its protocol in the entry;
(b) an entry has **at most one** vendor-native protocol; (c) every `configurable` feature is implemented by that protocol's driver
(a table `DriverKind -> [ConfigFeature]`, an exhaustive `match`, so a new feature does not compile until a driver or "none" is named);
(d) `tapo_https` requires a `[[protocols]]` port; (e) an entry for a `Tapo` configurator names `person`/`motion` events on `onvif`
only. Today's four entries pass (a) to (e) by inspection; the tests make it permanent.

**3.4 Connection budget.** Per camera: **one** event session per vendor channel (as ADR 0002 section 5 and ADR 0007) and **at most one**
short-lived **auxiliary** session at a time (opened per operation, closed after, never held): a configurator operation (Baichuan, Tapo), the
Dahua liveness request (5.2) or a Dahua `configManager` read. The auxiliary slot is **one lock per camera**, so these never overlap: a
vendor driver adds at most **2** concurrent sessions on a camera, and a configurator or read operation waits (up to 15 s, then
`unreachable`) while the liveness request holds it. Whether a cheap SoC tolerates
that next to RTSP main, sub and a live session is **not measured here** (ADR 0002 risk 4); the implementing tasks measure it on a camera
the owner lends and record it.

### 4. Cryptography and crates (SEC-7)

**4.1 What each driver needs** (primitive set only; byte layouts in 5):

| driver | primitives | provider |
|---|---|---|
| baichuan | MD5 (login digest), AES-128 in CFB (body encryption; the feedback width, the IV and the key derivation are **for the protocol note to establish**, 5.1: the prototype shows the library can do CFB128 with an IV the caller supplies), a table XOR for legacy bodies (no library) | `md-5`; `aws-lc-rs` `cipher` (`EncryptingKey::cfb128`, `DecryptingKey::cfb128`, `less_safe_encrypt` with an explicit IV) |
| dahua | MD5 and SHA-256 (RFC 7616 Digest), a client nonce | `md-5`; `aws-lc-rs` `digest::SHA256`; `getrandom` |
| tapo | MD5, SHA-256, SHA-1 (the camera's hashed-password steps), AES-128-CBC with PKCS#7 (the encrypted channel) | `md-5`; `aws-lc-rs` `digest` and `cipher::PaddedBlockEncryptingKey::cbc_pkcs7`; `getrandom` |

**4.1a Features and `getrandom` (SEC-7).** The direct `aws-lc-rs` edges use `default-features = false` and **only** the features the code needs;
the implementing task writes the minimal list from `cargo tree -e features` and records it (the prototype of M1 used the crate's defaults, so
the minimal list is **not measured**; the lock already unifies whatever `rustls` selects, and the ADR 0016 section 7 build pins apply to every
edge). `getrandom` is the **same version the `onvif` crate uses (`0.4.3`)**, `default-features = false`; no second version is added.

**4.2 Candidates** (versions from the offline registry cache; licence from `cargo info --offline`; "locked" is `Cargo.lock` of `855b8ee`):

| crate | version | licence | in `Cargo.lock` | use | verdict |
|---|---|---|---|---|---|
| `aws-lc-rs` | 1.19.0 | ISC AND (Apache-2.0 OR ISC) | **yes** (ADR 0016, approved 2026-12-04) | AES-CFB128, AES-CBC, SHA-1/256, HMAC | **use** (new direct edges from the 3 crates, no new lock entry) |
| `aws-lc-sys` | 0.47.0 | see ADR 0016 section 7 | **yes** | the library underneath | unchanged; the `AWS_LC_SYS_USE_SYSTEM` pins of ADR 0016 section 7 cover these crates too |
| `md-5` | 0.10.6 (latest 0.11.0) | MIT OR Apache-2.0 | **yes** (through `http-auth`, `retina`) | MD5 only (`aws-lc-rs` 1.19.0 has no MD5: `digest.rs` names none; M2) | **use** (a new direct edge; the version already in the lock) |
| `sha2` / `sha1` | 0.11.1 / 0.11.0 | MIT OR Apache-2.0 | yes | alternative for SHA-256 / SHA-1 | not used here: one library for hashes and AES |
| `aes` / `cfb-mode` | 0.8.4 / 0.8.2 | MIT OR Apache-2.0 | **no** | Option B | not adopted (fall-back) |
| `hmac` | 0.13.0 | MIT OR Apache-2.0 | **no** | not needed (no vendor uses HMAC) | not adopted |
| `rsa` | cached advisory `RUSTSEC-2023-0071` lists `>= 0.10.0` patched | | **no** | an RSA-1024 handshake, if a camera needs it (4.3) | not adopted; open risk 4 |
| `quick-xml` | 0.42.0 | MIT | yes (`onvif`) | Baichuan XML | use, under the `onvif` limits (5.1) |
| `hyper` / `hyper-util` / `http-body-util` | 1.12.0 / 0.1.21 / 0.1.5 | MIT | yes | Dahua and Tapo HTTP | use |
| `serde_json` | 1.0.154 | MIT OR Apache-2.0 | yes | Tapo JSON, journal values | use |

A cached advisory-database copy holds entries for `aws-lc-sys` (ADR 0016 section 7 lists them) and not for `md-5`, `aes`, `cfb-mode`,
`aws-lc-rs`, `sha1`, `cipher`; the implementing tasks run `cargo deny check` as ADR 0016 Decision 8.4 already requires. The licences
are all in `deny.toml`'s allow list; **no exception is needed**.

**4.3 RSA.** The community description of the older Tapo handshake involves an RSA key of 1024 bits; **which side generates the pair is not established** (the camera may send its public key, or the client may be expected to generate one and send the public half). **`aws-lc-rs`
1.19.0 does neither** (`KeyRejected("TooSmall")` for an RSA-1024 SPKI, `accepted` for RSA-2048: M1; its source documents 2048 to 8192
bits, and its `KeySize` enum has **no 1024-bit variant**, so it can neither load a camera's 1024-bit key nor generate one: both directions are unsupported). This ADR therefore decides: the Tapo driver implements **only the handshake variants that need no RSA** (the digest-challenge
and KLAP-style ones the ADR 0002 section 4 text names), and a camera that answers with an RSA-only handshake gets the typed error
`UnsupportedHandshake` (health: `driver_unsupported_firmware`). Whether the owner's camera needs RSA is **not known** (no camera was
contacted); open risk 4 names the decision rule.

**4.4 Inventory rows** (extends ADR 0016 section 5; the table there is the place a future audit reads, and the implementing tasks add
these rows to it in their PRs):

| # | call site | primitive | key / output | PQ status | action |
|---|---|---|---|---|---|
| 24 | `baichuan` login | MD5 digest of the camera's credentials and a camera nonce | 128-bit | **classical and weak**, a protocol fixed by the camera, over plaintext TCP on the LAN | residual (like item 15) |
| 25 | `baichuan` body | AES-128-CFB or a table XOR, **as the protocol note establishes** (width, IV and key derivation are not asserted here) | 128-bit key | classical; any IV the protocol fixes is a protocol fact, **not our choice** | residual |
| 26 | `dahua` | HTTP Digest, MD5 and SHA-256 (RFC 7616), `qop=auth` only | 128 / 256-bit | classical; on plaintext HTTP the responses are replayable per nonce | residual; SHA-256 preferred when offered (5.2) |
| 27 | `tapo` | SHA-256, SHA-1, MD5, AES-128-CBC over TLS | 128 / 256-bit | classical; **inside** the pinned TLS of section 6 | residual |
| 28 | `tapo` TLS | pinned-leaf client, ADR 0016 provider and groups | | hybrid offered, classical accepted (ADR 0016 section 2) | none |
| 29 | `dahua`, `tapo` | `getrandom::fill` client nonce, 16 bytes | | n/a | none |
| 30 | `baichuan` | `getrandom::fill` client nonce, 16 bytes | | n/a | none |

### 5. Protocol subsets and limits

**5.1 Baichuan (`wardenlens-baichuan`).**

- **Clean-room (owner ruling).** The implementer **must not open or copy the neolink source, its tests or its patches**
  (`spikes/s1-cameras/baichuan-probe/neolink-debug.patch` is neolink code: do not read it either). The first deliverable of the crate's
  task is a protocol note `docs/protocols/baichuan.md` (no site data, synthetic values) written from (a) this ADR and ADR 0002's measured
  facts, (b) Reolink's own published material, and (c) **byte captures of the owner's cameras taken on the LAN with the owner's
  approval**; a layout that cannot be established that way is **a question to the owner (`BLOCKED`)**, not a reason to read neolink. This
  ADR fixes **no byte layout**: none is measured in this repository, and writing one from memory would be an unchecked claim.
- **Message subset** (ids from ADR 0002 section 2, measured there): 1 login, 31 motion subscribe, 33 motion push (read-only to us),
  37 get service ports, 36 set service ports. **Nothing else is sent.** A message id outside the set in a camera reply is ignored and
  counted; it never reaches a parser.
- **Events:** `SignalSource` on the `Baichuan` channel: MSG 33 `AlarmEventList/AlarmEvent` `status` `MD`/`none` mapped to `Motion`
  active/inactive by ADR 0007 section 7; `AItype` is **parsed and ignored for events** until #78 answers (ADR 0002 risk 1; `ai_type` was
  `none` in all 32 observed pushes); the camera sends no time (`timeStamp` was 0), so `Arrival` is stamped by the driver (ADR 0007
  section 3); the first push after `Connected` re-emits the current level (change detection reset on reconnect). The channel width, the fixed-table XOR and the IV are **protocol facts the note establishes**, not asserted by this ADR.
- **Limits (SEC-2; checked before any allocation):** header read exactly, **`body_len` over 1 MiB closes the session** (the `onvif`
  crate's `MAX_BODY_BYTES`); before login completes, a body over **64 KiB** closes it; XML parsed with `quick-xml` with DOCTYPE and
  entities refused, depth **64**, **4,096** elements, text **4,096** bytes, attribute **256** bytes (the `onvif` `MAX_DEPTH`,
  `MAX_ELEMENTS`, `soap.rs` limits; one shared limits module is a follow-up, not a prerequisite); at most **64** frames per second are
  processed (the rest dropped and counted: a flooding camera cannot starve the executor).
- **Timeouts and liveness:** connect **3 s** (ADR 0002 section 5, tracked in #28), login reply **10 s**, an operation reply **10 s**.
  Pushes occur only on transitions (ADR 0002), so read-idle cannot tell quiet from dead: TCP keepalive **30 s idle, 10 s interval,
  3 probes**, plus a liveness read of MSG 37 **every 60 s** with a 10 s reply deadline; a failure emits `Lost` at once and reconnects
  with `Backoff::new(2 s, 30 s)` (core's `DEFAULT` is 2 s growing to 5 s, the ONVIF single-request contract for one-shot calls; this is
  a long-lived session with a different cap). Reconnect never stops except on a permanent error (credentials refused: no retry until the camera credential changes; the
  retry would otherwise lock the account).
- **Configurator:** `read(ServicePorts)` is MSG 37; `write` is MSG 36 carrying the `HttpPort`-style XML for the services in `Service`
  (ADR 0002 section 2 measured `httpPort` 80 and `enable`; `https`, `rtsp`, `rtmp`, `onvif` are read by the same message). `raw` is the
  XML body the camera returned for the setting, **re-parsed through the same bounded parser** before it is ever written back.
  **The typed `ServicePorts` value covers every element of the raw body** (a parser that meets an element it does not model fails the
  read with `UnsupportedFirmware` instead of dropping it), so the stale and drift comparisons of 9.3 over the typed value are comparisons of
  the whole body; a task that cannot meet that rule compares the raw bodies instead.
- **Credentials:** the camera credential comes from `CredentialSource` (ADR 0006 section 10); the password is used only inside the
  digest computation and its buffer is wiped on return; nothing is logged (`Debug` redacts).

**5.2 Dahua (`wardenlens-dahua`).**

- `GET /cgi-bin/eventManager.cgi?action=attach&codes=[All]` over HTTP Digest (ADR 0002 section 3), `multipart/x-mixed-replace`,
  parts `Content-Type: text/plain` with `Code=...;action=...;index=...`; the code table is ADR 0007 section 7's.
- **Digest:** hand-written RFC 7616 on the existing `hyper` client: `qop=auth` only (`auth-int` and an unknown `algorithm` are refused),
  `algorithm` `SHA-256` preferred when the challenge offers both, else `MD5`; `userhash` and `-sess` refused; the `WWW-Authenticate`
  header is bounded to **1 KiB**; nonce counter 8 hex digits; client nonce 16 random bytes in hex; **Basic is never answered** (the
  `ingest` rule of ADR 0002 open risks 13 and 15); the credential is sent only to the configured camera host (the host is
  never taken from a reply). **`stale=true`** in a challenge is answered **once** with a recomputed response on the same connection (a new
  nonce, counter reset); a second challenge in a row is a refusal. **A refusal** is a `401` that follows a response computed with a
  fresh challenge's nonce; a `401` to the first, challenge-less request is not.
- **Parser limits:** boundary at most **70** bytes (RFC 2046); a part's header block at most **8 KiB** and **32** headers; a part's body
  at most **8 KiB** (a real part is about 190 bytes, ADR 0002); at most **256** parts per second processed; a `Content-Length` that
  disagrees with the body, a missing boundary or a non-`text/plain` part closes the stream and reconnects.
- **Liveness:** `heartbeat=` is not honoured (ADR 0002 risk 3), a quiet scene held 330 s with no event, so read-idle is not a signal.
  TCP keepalive **30/10/3** plus **one** short request `GET /cgi-bin/magicBox.cgi?action=getSystemInfo` every **60 s** (5 s timeout,
  one connection, the second budget slot of 3.4): **two consecutive failures** emit `Lost` and reconnect. A refusal (above) ends the
  session as `CredentialsRefused`: **no retry until the camera credential changes or an admin asks**, and never more than **one login per
  camera per 60 s** (the lockout rule of 5.3 applies to Dahua too; the camera's account lock-out is the risk).
- **`RtspSessionDisconnect`** is the free client-presence signal of ADR 0002 section 3 and maps to `ClientDisconnect` (never stored).
  AI person events: none (ADR 0002 section 3). Config: `configManager.cgi?action=getConfig` reads only; no Dahua write is in scope.

**5.3 Tapo (`wardenlens-tapo`).**

- **Scope:** device state and settings only (the plan's "Tapo person/pet detection, line crossing, privacy mode controlled"); events stay on
  ONVIF PullPoint (`PT5S`, ADR 0002 section 4, ADR 0007). First features: `privacy_mode` and `person_detection`, both booleans; others later
  with the catalogue's `configurable` list and a driver table entry (3.3 c).
- **Handshake:** the variants without RSA (4.3), **and only those in which the camera proves it knows the password-derived secret before the
  client sends anything derived from the password** (a challenge-response in which the camera's proof, for example the server hash of a
  KLAP-style exchange, is checked first). A **hash-first** variant (the client sends an unsalted hash of the password in its first request,
  as the older digest forms are described to do) is **refused with `UnsupportedHandshake`**: an attacker who stands in for the camera
  would otherwise receive a replayable password hash from the first message. The exact request names, the key derivation and the hashed-password forms are
  **community-sourced and not verified** (ADR 0002 section 4); the task proves them against a camera the owner lends, within the lockout rule
  below, and records the observed responses as synthetic test vectors.
- **Lockout rule (ADR 0002 section 4: "account lockout risk"):** **at most one login attempt per camera per 60 s**; a response meaning
  "credentials refused" makes the session **permanent-failed** (`CredentialsRefused`) until the account's `credential_rev` (7.1) changes or
  an admin asks for a retry; no automatic retry loop on a refusal, ever. Transient failures (timeout, reset) retry with `Backoff` (base 5 s,
  cap 60 s).
- **Limits:** response body at most **256 KiB**; JSON depth **16** (`serde_json` with a depth guard, not the default recursion limit
  alone); header block 16 KiB; every string field bounded **256** bytes; unknown fields ignored, never reflected. Connect **3 s**, request
  **10 s**.
- **Credential:** the vendor account's credential (section 7) read through `VendorCredentials` at login time only, `Purpose` `local_api`.

### 6. Tapo transport: certificate pinned after an explicit, warned enrolment (`wardenlens-tls` gains two modes)

ADR 0016 section 4 and the Downstream line for #278 fix the frame: the vendor crate uses `wardenlens-tls`'s opaque connector, the
provider and groups are the shared ones, **verification is never disabled**, and a pinned camera certificate is **a verifier mode inside
`wardenlens-tls`**. Decisions:

1. **Two connector constructors** (names are #498's): `camera_enrol_connector()` and `camera_pinned_connector(expected: CameraLeaf)`.
   `CameraLeaf` is an opaque 32-byte SHA-256 of the DER end-entity certificate. Like `pinned_probe_connector` (ADR 0016 section 4a) the
   pinned verifier **checks the leaf bytes against the pin, skips name, chain, validity and EKU, and still verifies the handshake signature
   against the pinned key**, so the camera must prove it holds the key. The **BadSignature test of ADR 0016 section 4a (obligation 3) is
   repeated at every TLS version the connector allows.** The **enrolment** connector accepts **any** end-entity certificate (that is its
   purpose) but **still verifies the handshake signature against the leaf it shows** and has the same version and group limits as the
   pinned one; it therefore proves only that the peer holds the key of the certificate it presented. This is the one place this ADR
   **amends ADR 0016 section 4** (which says no client skips certificate trust); it never carries application data (3 below).
2. **Versions: TLS 1.3 only by default**, as ADR 0016 section 4a requires of a pinned connector (the TLS 1.2 signature path stays
   unreachable). **TLS 1.2 is not allowed until a recorded measurement says the camera needs it**: ADR 0016 section 4 permits 1.2 "only
   when ADR 0012 names a camera that needs it", and this ADR names **none**, because no camera was contacted (community reports that this
   device class is TLS 1.2-only are **not evidence**). The task runs `openssl s_client -tls1_3` and `-tls1_2` against a camera the owner
   lends, records the result on the PR, and **only if 1.3 is refused** proposes 1.2 for the pinned and enrolment connectors in an amendment
   that names the camera model, with the BadSignature test at both versions. **Owner action 2 and open risk 3.** Classical groups are
   accepted; the hybrid is offered first (ADR 0016 section 2).
3. **Enrolment is trust on first use with a stable-twice check; it is not authentication of the camera.** No second source exists
   (the fingerprint is not printed on a camera or shown by its app, as far as this ADR knows), so this ADR claims **none**. Rules:
   **the enrolment connection carries no credential and no request** (it completes the handshake with `camera_enrol_connector()`, reads the
   leaf, closes); the capture is made **by the service over its own network path to the camera's configured address**, never from an
   address the client posts. Steps (admin, CSRF always): `POST /api/v1/cameras/{id}/tls-pin/preview` returns
   `{"sha256":"<64 hex>","captured_at":"..."}`; `PUT /api/v1/cameras/{id}/tls-pin` with `{"sha256":"<64 hex>"}` makes the server **capture
   again** and store only if the new capture equals the posted value. **What that proves:** the certificate was the same twice in a few
   seconds (a changing impostor is caught); **what it does not:** that the first one was the camera's. An attacker who is already on the
   path at enrolment (ARP spoofing on the LAN) is pinned. That is the **residual (open risk 2)**, stated and not mitigated here.
   **A pin mismatch is never repaired automatically.** Re-enrolment after `tls_pin_mismatch` is a **separate action**
   (`PUT .../tls-pin` with `"replace":true` and the old fingerprint in the body), whose confirmation text says that a changed certificate
   may mean the camera was reset **or that something else is answering at the camera's address**; it writes a journal line (who, old and new
   fingerprint, time). Because no password-derived byte is ever sent before the camera has proved knowledge of the secret (5.3), a wrongly
   pinned impostor receives no password hash.
4. **Store:** index table `camera_tls_pins (camera_id TEXT PRIMARY KEY, sha256 BLOB NOT NULL CHECK (length(sha256) = 32), pinned_at_ms,
   pinned_by TEXT)` (a public fact about a device, not a secret; ADR 0006 keeps only sensitive values out of the index).
5. **Behaviour:** the Tapo driver sends a credential-derived value **only** over the pinned connector (and, per 5.3, only after the camera's
   proof); no pin means the Tapo driver does not start (health `tls_pin_missing`); a pin mismatch means `degraded: tls_pin_mismatch`,
   **never** a fallback to an unpinned or name-verified connection, and nothing password-derived is sent (the handshake fails before any
   request). The fingerprint is shown, never a certificate dump.
6. **Test obligations (in `wardenlens-tls`, through its `testing` feature):** accepts the pinned leaf; refuses another leaf with the same
   name; refuses the pinned leaf presented with a **different private key** (`BadSignature`) at each allowed version; the enrolment connector
   refuses to carry application data (a type-level guarantee: it returns the leaf and consumes the stream) and **verifies the handshake signature
   against the leaf it shows** (a peer presenting a leaf with another key is refused, at each allowed version); a mismatch sends **no byte** of a
   request (a fake peer counts bytes).

### 7. The generic vendor-account model (amends ADR 0002 section 4 and ADR 0006 section 10)

**7.1 Concepts.**

- **Vendor** (`VendorId`, `[a-z][a-z0-9_]{0,31}`, e.g. `tapo`): a public identifier that names a **descriptor** compiled into the
  binary. **Account** (`AccountLabel`, `[a-z0-9][a-z0-9_-]{0,31}`, operator-chosen, default `default`): one set of credentials at a vendor.
  **Grant**: the explicit opt-in of **one camera** to **one purpose** of **one account**. **Use**: one credential issue for a
  grant. Nothing connects, and no credential is read, without all three.
- **Descriptor** (a `const` in core, one per cloud-capable driver; the **only** thing a new cloud-backed driver adds besides its crate):

  ```rust
  pub struct VendorDescriptor {
      pub vendor: VendorId, pub display: &'static str,                    // shown by the UI as is
      pub auth: AccountAuth,                                               // UserPassword | Token
      pub purposes: &'static [PurposeDescriptor],
      pub egress: &'static [&'static str],                                 // exact host names a Cloud purpose may reach (8); empty for LAN-only
  }
  pub struct PurposeDescriptor { pub name: &'static str, pub text: &'static str, pub network: Network,    // Network::Lan | Network::Cloud
                               pub transport: Transport }                                              // Transport::Pinned | Transport::ProofFirst | Transport::Egress
  ```
  `name` is `[a-z][a-z0-9_]{0,31}`; `text` is at most 200 bytes of plain text the UI shows next to the checkbox, so **the consent text is
  in the descriptor, not in a UI component**. **Initial content:** `tapo`, `UserPassword`, one purpose `local_api` (`Network::Lan`: "Log in
  to this camera's local API with the account's credentials. Nothing leaves the local network."), `egress: []`.
- A drift test (TEST-9) over `DESCRIPTORS`: unique `vendor`; every `name` and `vendor` in its charset; every `Cloud` purpose has a
  non-empty `egress` list of **exact** lower-case host names (no wildcard, no IP literal, no scheme); a `Lan`-only descriptor has an empty
  list; `text` within 200 bytes and free of control characters; **every purpose that makes a driver read a vault credential is carried over
  the pinned `wardenlens-tls` connector (a `Lan` purpose on a TLS camera) or, when the descriptor says `Transport::ProofFirst`, only
  after the peer has proved knowledge of the secret (5.3)**: a purpose with neither is a drift-test failure. A `Cloud` purpose uses the
  egress connector (8.3) and TLS.

**7.2 Storage (no new storage for a new driver).**

| what | where | shape |
|---|---|---|
| the credential | **vault** (ADR 0006), `credential` kind for `UserPassword`, `secret` kind for `Token` | id `vendor:<vendor>:<label>:credential` or `...:secret` (matches ADR 0006 section 1's id charset; **the id never contains a value**: the vault's id rule (ADR 0006 section 1) refuses an id that contains the value, so an e-mail address used as a login name cannot appear in an id); value limits are ADR 0006's (4096 bytes per part; no NUL; user not empty) |
| the account's non-secret record | index `vendor_accounts` | below |
| the opt-ins | index `vendor_grants` | below |
| the recorded uses | index `vendor_uses` | below |

```sql
-- migration N (the next free number at implementation time; append-only)
CREATE TABLE vendor_accounts (
  vendor TEXT NOT NULL CHECK (length(vendor) BETWEEN 1 AND 32), account TEXT NOT NULL CHECK (length(account) BETWEEN 1 AND 32),
  auth_kind INTEGER NOT NULL CHECK (auth_kind IN (1, 2)),                 -- 1 user+password, 2 token
  credential_rev INTEGER NOT NULL DEFAULT 1 CHECK (credential_rev >= 1), -- +1 on every PUT; drivers re-login on a change
  created_at_ms INTEGER NOT NULL, created_by TEXT NOT NULL CHECK (length(created_by) BETWEEN 1 AND 64), updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY (vendor, account)) STRICT;
CREATE TABLE vendor_grants (
  camera_id TEXT NOT NULL REFERENCES cameras (id) ON DELETE CASCADE,
  vendor TEXT NOT NULL, account TEXT NOT NULL, purpose TEXT NOT NULL CHECK (length(purpose) BETWEEN 1 AND 32),
  granted_at_ms INTEGER NOT NULL, granted_by TEXT NOT NULL CHECK (length(granted_by) BETWEEN 1 AND 64),
  PRIMARY KEY (camera_id, vendor, account, purpose),
  FOREIGN KEY (vendor, account) REFERENCES vendor_accounts (vendor, account) ON DELETE CASCADE) STRICT;
CREATE TABLE vendor_uses (                                              -- one row per grant (FK, cascade): bounded by the 256 grants
  camera_id TEXT NOT NULL, vendor TEXT NOT NULL, account TEXT NOT NULL, purpose TEXT NOT NULL,
  first_used_at_ms INTEGER NOT NULL, last_used_at_ms INTEGER NOT NULL, uses INTEGER NOT NULL CHECK (uses >= 1),
  last_outcome INTEGER NOT NULL CHECK (last_outcome BETWEEN 1 AND 3),   -- 1 issued, 2 credentials_refused, 3 unreachable
  PRIMARY KEY (camera_id, vendor, account, purpose),
  FOREIGN KEY (camera_id, vendor, account, purpose) REFERENCES vendor_grants (camera_id, vendor, account, purpose) ON DELETE CASCADE) STRICT;
```

The index holds **no credential, no ciphertext and no login name** (ADR 0006 section 5: `index` never depends on `vault`); `purpose` and
`vendor` are public identifiers. `ON DELETE CASCADE` fires with `PRAGMA foreign_keys = ON`, which the open sequence sets (as for
`sessions`). **A removed grant removes its use row (cascade), a removed account removes its grants and so their uses; test: delete a grant,
an account and a camera and count the rows.** The mode check refuses before a use is recorded, so **no outcome "refused by mode" exists**;
outcomes 2 and 3 are set by the **driver through `VendorCredentials::report(camera, vendor, label, purpose, outcome)`** after the connection
attempt (outcome 1 is written when the credential is issued). **Limits (SEC-2):** the descriptor lookup, the vendor and label charsets and
the count limits are **checked before any vault write**, so a refused request leaves no entry; at most **32** accounts, **8** per vendor, **256** grants; a PUT body at most **16 KiB** and
`Content-Type: application/json`, schema `{"username":"..","password":".."}` (UserPassword) or `{"token":".."}` (Token) with **no other key**.

**7.3 The ports** (core, ARCH-3 generics; `cli` implements them over vault and index; `api` never depends on `vault`):

- `VendorAccountStore`: `put(vendor, label, secret)` (vault write **then** index upsert, in that order, so a crash leaves a vault entry the
  admin can overwrite and never an account row without a credential; the value is wrapped in `SecretString` from the request parser on and
  never `Debug`-printed), `delete` (**index rows first, in one transaction, then the vault entry, then the driver told**: a crash leaves at worst a vault entry with no
  account row, which the next PUT overwrites and a start-up sweep of `vendor:` ids without an account row removes and logs; never an account
  row without a credential), `list` (metadata only).
- `VendorCredentials`: `credential(camera, vendor, label, purpose) -> Result<Credential, VendorError>`; **the one function that opens the
  vault for a vendor id.** It checks, in this order, each with its own typed error and test (P6): (1) the mode permits vendor accounts (8);
  (2) a grant row exists for `(camera, vendor, label, purpose)` and the purpose is in the descriptor; (3) the vault entry exists; and only then
  (4) records the use (`uses + 1`, `last_outcome`, one `tracing` `info` line with account label, purpose and camera id, **never** the user name
  or value) and returns the `Credential` (redacting `Debug`, ADR 0006 section 10).
- A driver takes `V: VendorCredentials` as a generic and has no other way to the vault.

**7.4 What the UI and the API do** (descriptor-driven, so a new driver needs no UI work): `GET /api/v1/vendors` lists the descriptors
(`vendor`, `display`, `auth`, each purpose's `name`, `text` and `network`, and `"available": false` with the mode when 8 forbids it); the
UI draws the "add account" form from `auth` (two fields or one), the per-camera opt-in as one checkbox per purpose with its `text`, and the
"last used" column from `vendor_uses`. **No vendor name appears in a UI source file** (a source test matches each descriptor's `vendor`
as a **whole token**, delimited by non-identifier characters, so `ring` does not match `string` and `nest` does not match `nested`;
the test's self-test seeds both).

**7.5 The value never returns.** No route, log line, error body, OpenAPI example, journal row or health report contains a credential or
a login name: `GET` returns `{"vendor","label","auth","credential_rev","created_at","updated_at","grants":[...],"uses":[...]}` only. The test is
a seeded secret and login name scanned for in every response body and captured log of every route (the ADR 0006 section 7 matcher).
`vault list` shows the ids as for any entry (ADR 0006 section 10).

### 8. Mode `full` and the egress connector port (epic #343; ADR 0014 owns the port)

ADR 0014 is not merged; this ADR **states what it needs and nothing else**. Names are ADR 0014's; if it differs in naming, the
requirements below stand and ADR 0014 wins on names.

1. **Availability.** One pure core function `mode_permits_vendor_accounts(mode) -> bool`, an exhaustive `match` over ADR 0014's mode type
   (a new mode does not compile until decided, TEST-9): **true only for `full`**; an unknown or unreadable mode is **false** (fail closed).
2. **Where it is enforced (three places, each with a test):** the routes that **create, replace or opt in** (`PUT /api/v1/vendor-accounts/...`
   and `PUT /api/v1/cameras/{id}/vendor-grants/...`, the **real** paths of section 10; a prefix match on `/vendor-grants*` would match nothing)
   answer **`409 {"error":"mode_forbids"}`** (provisional; ADR 0014 may name the status and code); `VendorCredentials::credential` returns
   `VendorError::ModeForbids` **before it touches the vault** (so a route bug cannot leak a credential); and the `cli` driver registry does
   not start a driver whose descriptor purpose is granted (health `vendor_accounts: "disabled_by_mode"`, per camera `degraded:
   vendor_account_unavailable`). Accounts, grants and vault entries are **kept** (inert), not deleted, when the mode is not `full`. **`DELETE` of an account or a grant, and
   `GET` of the list (never a secret), work in every mode** (an owner who leaves `full` must still be able to remove a credential), and a
   test loops over every mode for those routes.
   **ONVIF events and camera changes that use the camera's own credential are not affected** by this rule; **a change whose driver needs a
   vendor account (Tapo) is**: 9.1 rule 5.
3. **Egress.** A purpose with `Network::Cloud` reaches a host **only** through ADR 0014's egress connector port. This ADR requires of it:
   **E1** the vendor crate gets a socket to a non-camera host **only** from the connector, and the request names `(vendor, account,
   purpose, host, port)`; **E2** the connector refuses unless the mode permits and the host is **exactly** in the descriptor's `egress` list
   (no wildcard, no redirect to another host, no IP literal); **E3** one audit line per connection with those five fields and **no** path,
   query or body; **E4** TLS only, through `wardenlens-tls`'s client (the root store for public servers is ADR 0014's and ADR 0016
   section 4's open point: no `webpki-roots`, its licence is not allowed). A driver with a `Cloud` purpose takes the connector as a generic
   `E: EgressConnector`; a LAN-only driver takes none and gets its socket address **only** from `Camera::host()` and the catalogue port
   (a typed `CameraEndpoint`), so "which hosts a driver may reach" is a type question.
4. **What this ADR's drivers do.** Baichuan, Dahua and Tapo make **no connection outside the camera's own address**; Tapo's use of the
   cloud account is `Network::Lan` (the account is only the password the camera's local API checks). They therefore do not call the
   connector, and **no cloud-backed driver is built here**; E1 to E4 are the contract the first one must meet, and the descriptor drift
   test (7.1) is what makes a `Cloud` purpose without an allow-list fail the gate.

### 9. Camera changes (D4, plan rules)

**9.1 Refusal policy** (pure, core, evaluated in this order for **propose, apply and revert**; each refusal a distinct typed error and HTTP code, each with a test):

| # | rule | refusal |
|---|---|---|
| 1 | `cameras.allow_changes` is true **or** the camera id is in `cameras.lent` (staging lends a camera explicitly) | `changes_disabled` (403) |
| 2 | the principal is an admin (ADR 0009 route table: `Admin`, CSRF `Always`) | `forbidden` (403, the route table) |
| 3 | the model's catalogue entry lists the feature in `configurable` | `feature_not_configurable` (422) |
| 4 | the intent is allowed for the feature: `Service` has no `baichuan`; **disabling a service Wardenlens uses for this camera** (`rtsp`; `onvif` while an ONVIF source is planned) is refused | `would_break_ingest` (422) |
| 5 | the driver for the camera's vendor-native protocol exists and the camera's credential resolves; **when the driver needs a vendor account (Tapo), the mode permits vendor accounts (8.1) and the grant exists (7.3)** | `driver_unavailable` (503); `mode_forbids` (409) for the mode, `grant_missing` (409) for the opt-in |
| 6 | fewer than **8** open changes for the camera, **counting only `proposed` rows with `expires_at_ms > now`** (stale proposals are expired lazily first) | `too_many_proposals` (409) |

**9.2 States and transitions** (stable codes; a pure table in core, exhaustively tested including every illegal pair):

| code | state | enters from | by |
|---|---|---|---|
| 1 | `proposed` | (new) | `POST .../changes` (read-only on the camera: it reads `before`, computes `after` and the diff, writes the journal) |
| 2 | `applying` | `proposed` | `POST .../apply` (compare-and-set; written **before** the camera is touched) |
| 3 | `applied` | `applying` | the write succeeded **and the read-back equals `after`** |
| 4 | `reverting` | `applied`; **`failed`, only for the recoverable codes of 9.3a** | `POST .../revert` |
| 5 | `reverted` | `reverting` | the write succeeded and the read-back equals `before` |
| 6 | `failed` | `applying`, `reverting` | any other end (failure code below); also `proposed` when the camera's generation changed (code 9) |
| 7 | `expired` | `proposed` | `now > expires_at` (a lazy check on read and a start-up sweep) |

`reverted` and `expired` are terminal; `failed` is terminal **except** for the recovery of 9.3a. `apply` and `revert` are idempotent on a retry that finds the target state already
reached (a repeated `apply` of an `applied` change returns it, 200).

**9.3 Apply, step by step.** (1) policy 9.1; (2) CAS `proposed -> applying` **only while `expires_at_ms > now`** (an expired proposal becomes `expired` and is refused,
`409 proposal_expired`) and **only while the camera's generation (9.5) equals the change's** (else `failed(camera_replaced)`, nothing
written); **one `applying` or `reverting` change per camera**: a partial unique index, else `409 change_in_progress`; (3) **re-read** the camera: if the value is not equal to the stored `before` the change
is `failed(stale)` and **nothing is written** (someone changed the camera since the preview); (4) `write(after)`; (5) read back with up to
3 attempts 2 s apart, extended by `cameras.change_verify_deadline_secs` (default **120 s**) when the connection drops (a camera that
reboots after a write; ADR 0002 risk 9: whether it does is untested): equal to `after` is `applied`; not equal is `failed(verify_mismatch)`
**and an automatic restore write of `before` is tried once, its outcome recorded**; no answer in time is `failed(verify_timeout)` with **no
restore** (the camera may be rebooting; the state says "needs attention"). Every transition is one journal transaction with the actor.
**Revert** is the mirror image: allowed from `applied` (and from `failed` as in 9.3a); the same generation check; re-read; if the current value is not `after` it is `failed(drifted)` and
**nothing is written** (a later change made by someone else is not overwritten); otherwise write `before` (from `before_raw` when present,
re-parsed), read back, `reverted`.
**A crash** mid-write leaves `applying` or `reverting`: `serve` resolves each at start-up by one read (**refused with `failed(camera_replaced)`
and no read at all when the generation differs**): equal to the target is `applied` or
`reverted`; equal to the origin is `failed(interrupted)`; neither is `failed(interrupted)` and a health flag (the same read is the
only action; it **never writes**).

**9.3a Recovery from `failed` (a route back to the camera's old value).** A failure can leave `after` on the camera with the journal saying
`failed` (a write whose read-back timed out because the camera rebooted, a read-back that differs and whose restore also failed, a crash
that wrote, an unreachable camera during revert). So **`failed -> reverting` is allowed for the codes 3 `verify_mismatch`, 4
`verify_timeout`, 5 `unreachable` and 7 `interrupted` only**, by the same `POST .../revert`, and **only if a fresh re-read equals `after`**
(the same drift rule as a revert from `applied`) and the generation check holds; otherwise the request is refused (`409 not_applied`, nothing
written, state unchanged) and the admin proposes a new change from the camera's actual value. The codes 1 `stale`, 2 `write_refused`, 6
`credentials_refused`, 8 `drifted`, 9 `camera_replaced` and 10 `vendor_unavailable` never wrote and are **not** recoverable. A recovery that
fails is again `failed` (a log row each time). **State-table test obligation:** the table test of 9.2 enumerates every (state, failure code,
action) triple and asserts exactly the transitions above, including that `failed(stale)` cannot be reverted and `failed(verify_timeout)`
can, and an integration test runs: apply, camera reboots past the deadline, `failed(verify_timeout)`, revert after the camera returns.

**9.4 Failure codes** (stable, `failure` column): 1 `stale`, 2 `write_refused`, 3 `verify_mismatch`, 4 `verify_timeout`, 5 `unreachable`,
6 `credentials_refused`, 7 `interrupted`, 8 `drifted`, 9 `camera_replaced` (the camera id now names another device or host: 9.5),
10 `vendor_unavailable` (the mode or the grant stopped a vendor-account driver mid-change). A change never carries a credential, host or raw camera payload in a failure.

**9.5 Journal (index; append-only history, mutable current row).**

```sql
CREATE TABLE camera_changes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  camera_id TEXT NOT NULL CHECK (length(camera_id) BETWEEN 1 AND 32),          -- no FK: removing a camera keeps its journal
  camera_gen INTEGER NOT NULL CHECK (camera_gen >= 1),                         -- the camera's generation when proposed (below)
  feature INTEGER NOT NULL CHECK (feature BETWEEN 1 AND 255),                  -- ConfigFeature::code
  driver INTEGER NOT NULL CHECK (driver IN (1, 2, 3)),
  state INTEGER NOT NULL CHECK (state BETWEEN 1 AND 7),
  before_json TEXT NOT NULL CHECK (length(before_json) <= 4096), after_json TEXT NOT NULL CHECK (length(after_json) <= 4096),
  before_raw BLOB CHECK (before_raw IS NULL OR length(before_raw) <= 8192),
  actor_kind INTEGER NOT NULL CHECK (actor_kind IN (1, 2)), actor_ref TEXT NOT NULL CHECK (length(actor_ref) BETWEEN 1 AND 64),  -- 1 user name, 2 token id
  created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL, applied_at_ms INTEGER, reverted_at_ms INTEGER,
  failure INTEGER CHECK (failure IS NULL OR failure BETWEEN 1 AND 255)) STRICT;
CREATE INDEX camera_changes_camera ON camera_changes (camera_id, id DESC);
CREATE UNIQUE INDEX camera_changes_one_active ON camera_changes (camera_id) WHERE state IN (2, 4);
CREATE TABLE camera_generations (camera_id TEXT PRIMARY KEY, gen INTEGER NOT NULL CHECK (gen >= 1)) STRICT;   -- survives the camera's deletion
CREATE TABLE camera_change_log (                                                -- append-only except the retention delete below
  change_id INTEGER NOT NULL REFERENCES camera_changes (id), seq INTEGER NOT NULL, at_ms INTEGER NOT NULL,
  from_state INTEGER NOT NULL, to_state INTEGER NOT NULL, actor_kind INTEGER NOT NULL, actor_ref TEXT NOT NULL, failure INTEGER,
  PRIMARY KEY (change_id, seq)) STRICT;
CREATE TRIGGER camera_change_log_no_update BEFORE UPDATE ON camera_change_log BEGIN SELECT RAISE(ABORT, 'append-only'); END;
CREATE TRIGGER camera_change_log_retention BEFORE DELETE ON camera_change_log
  WHEN NOT EXISTS (SELECT 1 FROM camera_changes c WHERE c.id = OLD.change_id AND c.state IN (5, 6, 7)
                   AND c.updated_at_ms < unixepoch() * 1000 - 31536000000)
  BEGIN SELECT RAISE(ABORT, 'retention'); END;
CREATE TRIGGER camera_changes_retention BEFORE DELETE ON camera_changes
  WHEN OLD.state NOT IN (5, 6, 7) OR OLD.updated_at_ms >= unixepoch() * 1000 - 31536000000
  BEGIN SELECT RAISE(ABORT, 'retention'); END;
```

**Camera generation (a re-used or re-pointed camera id must never receive another device's revert).** `camera_generations.gen` is
incremented by the registry writer **on every create of a camera id and on every change of its host, port or model** (including a
delete followed by an add of the same id, which the table survives because it is not tied to `cameras` by a foreign key). A change records
the generation current when it was proposed; apply, revert, the 9.3a recovery and the start-up resolution all compare it with the current
one and refuse on a mismatch (`camera_replaced`, nothing written, no read). The host itself lives in the vault (ADR 0006), so the registry
writer's host changes are the only place the counter can be bumped: **a test per writer entry point** (`camera add`, `camera set`, `import`)
shows the bump, and a missed entry point is a finding. Residual: a camera whose address is re-assigned by DHCP to another device without any
Wardenlens-side edit is not detected here (the stale check 9.3 step 3 is the remaining defence).

**Retention.** `updated_at_ms` is the time of the last transition. **Prune** (one transaction, run by the existing event prune cadence)
deletes, for changes in a terminal state (5 `reverted`, 6 `failed`, 7 `expired`) whose `updated_at_ms` is older than **365 days**: **the
`camera_change_log` rows first, then the `camera_changes` row**; the two `BEFORE DELETE` triggers abort a delete of anything younger or in a
non-terminal state, so the log stays append-only for everything else, and raw SQL cannot shorten history. At most **10,000** `camera_changes`
rows; beyond that a new proposal is refused (`journal_full`, 507) **until the prune frees rows**. **Test obligations:** a row at 365 d + 1 ms
in each terminal state is pruned with its log; at 365 d - 1 ms it is not; a non-terminal row of any age is not; deleting a log row by
itself, or updating one, aborts; a journal at the 10,000 cap accepts a proposal after the prune ran on aged terminal rows (a mutation that
drops the log-first order, the state condition or the age condition fails a named test). `before_json`/`after_json` are the typed values of 2 (no secrets by construction); `before_raw` is the camera's
own bytes, driver-private and bounded, used only for exact restore. The leak scan (ADR 0006 section 7) is run over a journal export in
the tests.

### 10. Routes (ADR 0009 section 6.2 rows; all `Admin`, CSRF `Always` for unsafe methods and `Never` for `GET`, session or bearer token)

`wardenlens-api` takes the ports of section 2 and 7.3 as generics; a route without a table row is `403`.

| route | purpose | body and limits |
|---|---|---|
| `GET /api/v1/vendors` | descriptors (7.4) | |
| `GET /api/v1/vendor-accounts` | account metadata, grants, uses (never a value) | |
| `PUT /api/v1/vendor-accounts/{vendor}/{label}` | create or replace the credential (**the service writes the vault: ADR 0006 section 10 amendment**); `credential_rev` + 1 | 16 KiB JSON, schema per `auth`, no other key; `{"credential_rev":n}` returned |
| `DELETE /api/v1/vendor-accounts/{vendor}/{label}` | remove the credential, the grants and the uses (**works in every mode**, 8.2) | |
| `PUT /api/v1/cameras/{id}/vendor-grants/{vendor}/{label}` | opt the camera in: `{"purposes":["local_api"]}` (each must be in the descriptor; replaces the camera's set for that account **by diff**: an unchanged purpose keeps its row and its use history) | 1 KiB |
| `DELETE /api/v1/cameras/{id}/vendor-grants/{vendor}/{label}` | opt out | |
| `POST /api/v1/cameras/{id}/tls-pin/preview`, `PUT /api/v1/cameras/{id}/tls-pin` | section 6.3 | `{"sha256":"<64 hex>"}`; after a mismatch `{"sha256":"..","replace":true,"old_sha256":".."}` (6.3) |
| `GET /api/v1/cameras/{id}/changes` | list (`limit` 1..=100, default 20, `cursor`) | |
| `POST /api/v1/cameras/{id}/changes` | propose: `{"feature":"service_ports","intent":{"set_service_enabled":{"service":"http","enabled":true}}}` | 1 KiB; `201` with the change |
| `GET /api/v1/cameras/{id}/changes/{change}` | one change | |
| `POST /api/v1/cameras/{id}/changes/{change}/apply`, `.../revert` | 9.3 | empty body; `200` with the change; `409` for `stale`, `drifted`, `change_in_progress`, `proposal_expired`, `not_applied`, `camera_replaced`, `mode_forbids`, `grant_missing`; `revert` also accepts a `failed` change in the recoverable codes of 9.3a |

A change is returned as `{"id":17,"camera":"cam-a","feature":"service_ports","state":"proposed","before":{...},"after":{...},
"diff":[{"path":"http.enable","before":false,"after":true}],"actor":{"kind":"user","name":"admin1"},"created_at":"2026-12-05T10:00:00Z",
"expires_at":"2026-12-05T10:15:00Z","applied_at":null,"reverted_at":null,"failure":null}` (RFC 3339 as the API's `rfc3339` module; `diff`
at most **64** entries; `failure` the code name). Errors are `{"error":"<code>"}` only (ADR 0009 section 6.3). Every route lands in the
route-table loop test of ADR 0009 section 6.2 (a viewer is `403`, unauthenticated `401`, `HEAD` follows its `GET`).

### 11. Config keys and defaults

| key | default | bounds | meaning |
|---|---|---|---|
| `[cameras] allow_changes` | `false` | bool | the staging default; production sets `true` (plan rule) |
| `[cameras] lent` | `[]` | at most 64 valid camera ids | a camera staging may change although `allow_changes` is false |
| `[cameras] change_proposal_ttl_secs` | 900 | 60..=3600 | a proposal's life |
| `[cameras] change_verify_deadline_secs` | 120 | 10..=600 | how long apply and revert wait for the camera to answer again |

A `lent` id that is not a valid camera id, a duplicate, or a number out of bounds is a config error at load (typed, no value echoed).
The mode of 8 is ADR 0014's key and is not defined here. **ADR 0013 (#279, not merged) is expected to add to these keys**: `allow_changes`
refused (a config error) in the staging deployment, and `lent` required to be a subset of `restream.direct`. The keys here are **provisional
against it** (open risk 11).

### 12. What is logged, never logged, and health

`tracing` fields: camera id, vendor, account **label**, purpose, change id, state, failure code, driver, negotiated TLS group (ADR 0016).
Never: a credential, a login name, an address, a camera payload, a certificate body, the raw `before_raw`. Health (ADR 0004 `status`,
additive keys, owned by the `serve` task): per camera the driver states of 3.2 (`ok`, `degraded:<cause>`, `driver_missing`,
`tls_pin_missing`, `tls_pin_mismatch`, `vendor_account_unavailable`, `driver_unsupported_firmware`, `credentials_refused`).

## Measurements

Synthetic data only; the prototype lived in a `mktemp -d` directory under the session scratchpad, was built `--release --offline` from the
crates already in the local registry cache (`cargo run --release --offline`, `AWS_LC_SYS_USE_SYSTEM=0` as ADR 0016 pins it, cargo 1.100.0), and
**the directory (with its 71 MiB target) was deleted afterwards**. No crate was added to the workspace; `Cargo.toml`, `Cargo.lock` and
`deny.toml` are unchanged by this ADR. No camera was contacted.

**M1: the primitives the decision rests on** (the source is Appendix A; the build took 37.5 s):

| check | result |
|---|---|
| AES-128-CFB128 with a caller-chosen IV, NIST SP 800-38A F.3.13 block 1 (`EncryptingKey::cfb128` + `less_safe_encrypt(.., EncryptionContext::Iv128)`) | `3b3fd92eb72dad20333449f8e83cfb4a`, equal to the NIST value |
| the same ciphertext decrypted with `DecryptingKey::cfb128` and the explicit IV | `6bc1bee22e409f96e93d7e117393172a`, equal |
| CFB128 on a 5-byte body (not a block multiple; protocol bodies are any length) | round trip `hello` |
| AES-128-CBC, PKCS#7 (`PaddedBlockEncryptingKey::cbc_pkcs7`), NIST F.2.1 block 1 with an explicit IV | `7649abac8119b246cee98e9b12e9197d`, equal; 16 bytes in, 32 out; round trip equal |
| MD5 `abc` (`md-5` 0.10.6, RFC 1321) | `900150983cd24fb0d6963f7d28e17f72`, equal |
| SHA-256 `abc` (`aws_lc_rs::digest`) | `ba7816bf...15ad`, the known value |
| RSA public key, SPKI DER from `openssl 3.5.5`: 1024 bits / 2048 bits (`PublicEncryptingKey::from_der`) | **`KeyRejected("TooSmall")`** / `accepted` |
| control: `PrivateDecryptingKey::generate(KeySize::Rsa2048)` | ok |

Not established: `PrivateDecryptingKey::from_pkcs8` returned `InvalidEncoding` for **both** the 1024- and the 2048-bit `openssl genpkey`
DER (a cause was not investigated; the 2048-bit control is the generated key above). Whether either hybrid or classical ciphers match a
camera's own variant (IV, key derivation, padding) is **not measured**: no camera was contacted.

**M2: facts read from the registry cache and the lock** (not run): `aws-lc-rs` 1.19.0 `src/digest.rs` defines SHA-1 (`SHA1_FOR_LEGACY_USE_ONLY`),
SHA-2 and no MD5; `src/cipher.rs` has AES-128/192/256 in CBC, CTR, CFB1, CFB8, CFB128, OFB and ECB with a less-safe explicit-IV API;
`src/rsa/key.rs` documents RSA 2048 to 8192 bits. `cargo tree --offline -i md-5` in the workspace: `md-5 0.10.6` is reached only through
`http-auth` from `retina` (the vendored `third_party/retina`, ADR 0002 section 13), so a direct edge adds **no** lock entry. `Cargo.lock`
has `cipher` 0.5.2 and `inout` 0.2.6, and no `aes`, `cfb-mode`, `cbc`, `hmac` or `rsa`. `cargo info --offline` for `aes`, `cfb-mode`,
`md-5`, `sha2`, `sha1`, `hmac`, `cipher`: licence `MIT OR Apache-2.0` for each (`cbc` is absent from the cache).

## Consequences

- Easier: a new vendor driver is a crate plus a descriptor row; accounts, grants, the consent text, the "last used" column and the mode and
  egress checks are shared; every camera write has a before snapshot, an approval, a read-back and a revert; no new crate enters `Cargo.lock`.
- Harder: three crates and the `wardenlens-tls` additions (sections 1 and 6); the service now writes the vault (section 7); a clean-room
  Baichuan implementation needs captures from a real camera and the owner's approval (5.1); the camera pin needs an explicit enrolment step.
- Must now be done: the back-references in ADR 0002, 0004, 0006, 0009 and 0016 (done here), and the Downstream tasks below.

## Open risks and follow-ups

1. **The Baichuan wire layout and key derivation are unverified in this repository** (5.1): the crate's first task writes the protocol
   note from captures; if it cannot without reading neolink, it asks the owner.
2. **Connection budget on a cheap camera** (3.4): two vendor sessions plus RTSP main, sub and live are not measured; the first driver task
   measures and, if a camera refuses, lowers the budget to **one** (the configurator waits for the event session to be idle) and records it.
3. **Tapo TLS version and handshake variants are community-sourced** (5.3, 6.2): the default is **TLS 1.3 only**; 1.2 enters only after a
   recorded measurement on a lent camera (Owner action 2), by an amendment that names the camera model.
4. **RSA-1024 handshakes are unsupported** (4.3). **Decision rule:** if the owner's camera needs RSA, a separate ticket proposes a crate (the
   RustCrypto `rsa` line, advisory `RUSTSEC-2023-0071`, patched `>= 0.10.0` in the cached database, which must be re-checked) and needs the
   owner's approval; **this ADR does not authorise it.**
5. **Lockout:** a wrong cloud password retried would lock the account; the rules of 5.3 (one attempt per 60 s, no retry after a refusal) are
   the mitigation, and a refusal needs a human.
6. **Reboot after a write is untested** (ADR 0002 risk 9): 9.3's deadline and "no restore while rebooting" assume it can happen.
7. **A Cloud purpose is hypothetical today** (8.4): E1 to E4 are untested against a real connector until ADR 0014 and a first cloud-backed
   driver exist; the drift test is the only enforcement now.
8. **The service holds a vault write path** (ADR 0006 amendment): a `vault rekey` while `serve` runs must not interleave with a PUT; the
   implementing task reads ADR 0006 section 6 and states how `serve` re-opens (follow-up if it does not).
9. **Plain-text camera protocols** stay plain (ADR 0016 items 15, 21, rows 24 to 26 here).
10. **The mode `full` list and the egress port are ADR 0014's**; a conflict with section 8 is resolved by amending whichever ADR merges second.
11. **ADR 0013 (#279) is not merged** and is expected to constrain section 11 (`allow_changes` refused in staging; `lent` a subset of
    `restream.direct`) and to say what a restreamed camera is (the `restreamed` input of 3.2); the conflict rule of item 10 applies.
12. **Pin enrolment is trust on first use** (6.3): the stable-twice check catches a changing impostor, not one present from the first
    capture (ARP spoofing on the LAN at enrolment). Mitigations that exist: no password-derived byte before the camera's proof (5.3); a
    mismatch is never auto-repaired and re-enrolment is a separate warned action with a journal line. Residual accepted; a better anchor (a
    fingerprint the camera or its app shows) would replace it if one exists.
13. **A camera id's generation covers Wardenlens-side edits only** (9.5): a DHCP re-assignment is caught only by the stale check.
14. **`unixepoch()` in the retention triggers** reads the host clock; a clock set far into the future would let a prune delete young
    terminal rows. The prune task bounds the clock the same way ADR 0007's prune does (it refuses a clock step beyond its own sanity bound).

## Owner actions

None is applied by this ADR; nothing was installed.

| # | needs the owner's approval (SEC-8) | what | status |
|---|---|---|---|
| 1 | **new direct dependency edges, no new `Cargo.lock` entry:** `aws-lc-rs` 1.19.0 (ISC AND (Apache-2.0 OR ISC)) and `md-5` 0.10.6 (MIT OR Apache-2.0) from `wardenlens-baichuan`, `wardenlens-dahua` and `wardenlens-tapo`; `aws-lc-rs` with `default-features = false` and a minimal feature list the task records (4.1a); plus `quick-xml`, `hyper`, `hyper-util`, `http-body-util`, `serde_json`, `tokio`, `bytes` and `getrandom` 0.4.3 edges (all locked, MIT or Apache-2.0) | the vendor crates | requested |
| 2 | **the two `wardenlens-tls` modes** of section 6 (`camera_enrol_connector`, `camera_pinned_connector`), **TLS 1.3 only**; **TLS 1.2 is not approved**: it needs a recorded `openssl s_client` measurement on a camera the owner lends and a later amendment naming the model. This row also records the one amendment of ADR 0016 section 4 (the enrolment connector): a decision, no crate | #498 | requested |
| 3 | **the descriptor model, the `vendor:` vault id family and the service write** (ADR 0006 section 10 amendment) | policy | requested (rulings of 2026-11-28 already cover the intent) |
| 4 | **`cameras.allow_changes` default `false`** and `lent` | policy | requested |
| 5 | **a lent camera and an owner-approved LAN capture** for the Baichuan note, the Tapo handshake and TLS version, and the connection-budget measurement (open risks 1 to 3) | tasks, after this ADR | requested |
| 6 | **not requested:** the RustCrypto `aes`, `cfb-mode`, `cbc` and `rsa` crates (4.2, 4.3) | | none |

## Downstream

Ticket edits to mirror (the controller applies them; none is applied here). Epic #17 tasks are not filed yet; **each task carries the
criteria below**. Every task also carries ADR 0016 Decision 8's gate steps where it touches TLS.

| task (new ticket) | what this ADR fixes for it |
|---|---|
| core: `camera::change` and `vendor` | the types, ports and state table of 2 and 9.2; `plan_drivers` and its catalogue tests 3.3 (a) to (e); `ConfigFeature::code`; the policy 9.1 as a pure function with one test per refusal and a mutation check for each (a removed `?`, a forced-true `allow_changes`); `VendorDescriptor` and its drift test (7.1, including the `Transport` rule); `mode_permits_vendor_accounts` as an exhaustive `match` with a table test; **the state-table test of 9.3a** (every state, failure code and action triple); `plan_drivers` with the `restreamed` input |
| index: migrations | the DDL of 7.2 and 9.5 (one migration each, append-only), the partial unique index test (two `applying` rows for one camera refused), the append-only triggers (UPDATE and DELETE on the log abort), the retention triggers, prune order and the 10,000 cap with the test obligations of 9.5, `camera_generations` and its bump at every registry writer entry point, the `vendor_uses` cascade test (7.2), `camera_tls_pins`; a read-only open of an older index reports `NeedsMigration` |
| `wardenlens-tls`: camera modes | section 6 in full (1 to 6) |
| `wardenlens-baichuan` | 5.1: the protocol note first; the message subset, limits and timeouts as numbers; `SignalSource` with reset-on-reconnect; `CameraConfigurator` for `ServicePorts`; tests with a fake camera: a truncated frame, `body_len` 1 MiB + 1, an unknown message id, an XML bomb (depth 65, 4,097 elements), a flooding peer (65 frames/s), a refused login (no retry), a quiet connection then a dead one (liveness) |
| `wardenlens-dahua` | 5.2: Digest (MD5 and SHA-256 vectors from RFC 7616; `auth-int`, `-sess`, `userhash`, Basic refused; `stale=true` answered once), parser limits, liveness, the auxiliary-session lock (3.4), `CredentialsRefused` ends the session and the one-login-per-60 s rule |
| `wardenlens-tapo` | 5.3 and 6: handshake variants without RSA and **proof-first only** (`UnsupportedHandshake` for RSA and for hash-first, one test each), the lockout rule, limits, pinned transport; first features `privacy_mode`, `person_detection` |
| cli: wiring | the driver registry from `plan_drivers`; `VendorAccountStore`, `VendorCredentials` (the order of 7.3 with one test per error variant, **a mutation that swaps (1) and (3) fails**) and `ChangeJournal` over vault and index; start-up resolution of `applying`/`reverting` (9.3, it never writes); the mode check at the driver registry |
| API: vendor and change routes | section 10, the route-table rows, the 409 codes, the seeded-secret leak test (7.5), the descriptor-driven UI test (7.4); `GET` never returns a value; **a mode loop: DELETE and GET of accounts and grants succeed in every mode, PUT is `409` outside `full`, on the real paths of section 10** |
| catalogue: `cameras/tp-link/tapo-c110.toml` | its quirk "Wardenlens does not use that API" is replaced by the ADR 0012 text (local API used for settings with the vendor account, events stay ONVIF); the tests of 3.3 still pass |
| UI: Settings, Vendor accounts and camera changes | rendered from the descriptors only; the preview diff, the confirm step, revert; no vendor name in a UI source file |
| end-to-end verification | the full flow against fakes for each driver: propose, apply, stale (a changed camera), verify mismatch with restore, crash during apply (resolved at start-up), revert, drifted revert |

## Appendix A: prototype (outside the workspace, deleted afterwards)

`Cargo.toml`: `aws-lc-rs = "=1.19.0"`, `md-5 = "=0.10.6"`, edition 2021, built `--release --offline`. Test keys were made with
`openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:{1024,2048} -outform DER` and
`openssl rsa -inform DER -in rsaN.der -pubout -outform DER -out rsaN.spki.der` (throwaway, never committed). Abridged `src/main.rs`:

```rust
use aws_lc_rs::cipher::{DecryptingKey, DecryptionContext, EncryptingKey, EncryptionContext,
    PaddedBlockDecryptingKey, PaddedBlockEncryptingKey, UnboundCipherKey, AES_128};
use aws_lc_rs::iv::FixedLength;
use aws_lc_rs::rsa::{KeySize, PrivateDecryptingKey, PublicEncryptingKey};
use md5::{Digest, Md5};
// key 2b7e151628aed2a6abf7158809cf4f3c, iv 000102030405060708090a0b0c0d0e0f, pt 6bc1bee22e409f96e93d7e117393172a
let enc = EncryptingKey::cfb128(UnboundCipherKey::new(&AES_128, &key)?)?;
enc.less_safe_encrypt(&mut buf, EncryptionContext::Iv128(FixedLength::from(&iv)))?;        // -> 3b3fd92e...
let dec = DecryptingKey::cfb128(UnboundCipherKey::new(&AES_128, &key)?)?;
dec.decrypt(&mut buf, DecryptionContext::Iv128(FixedLength::from(&iv)))?;                  // -> 6bc1bee2...
let pe = PaddedBlockEncryptingKey::cbc_pkcs7(UnboundCipherKey::new(&AES_128, &key)?)?;
pe.less_safe_encrypt(&mut v, EncryptionContext::Iv128(FixedLength::from(&iv)))?;           // first block 7649abac...
Md5::digest(b"abc");                                                                        // 900150983cd24fb0...
aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, b"abc");
PublicEncryptingKey::from_der(&spki_1024)  // Err(KeyRejected("TooSmall"))
PublicEncryptingKey::from_der(&spki_2048)  // Ok
```
