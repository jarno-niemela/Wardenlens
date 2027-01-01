# 0012. Vendor event drivers, vendor accounts and camera changes

- Status: proposed
- Date: 2026-12-05
- Ticket: #278 (epic #17)
- Number: `docs/adr/0012-*` did not exist on `origin/main` at `855b8ee` (0013 is #279, 0014 is #345 and 0015 is #372, all merged
  since; 0016 was merged before), so the ticket's number is used.
- Amended by #762 (owner ruling 2026-12-20, recorded on #316): researcher sources (section 5.1 here).
- Amended by ADR 0020 (#876): section 10 (a bearer token needs the permission `manage_cameras`; vendor accounts and vendor grants need it for all cameras).
- Amended by ADR 0022 (#948): sections 3.4 and 5.1 (requests over the open event session, more messages), 9 (a fixed list of settings is written directly) and 11 (`lent` for every control in staging); ADR 0022 sections 1, 2 and 5.
- Amended by #282 (controller ruling on `docs/protocols/dahua-cgi.md` note Q4, 2026-12-21): the Dahua multipart parser tolerates a missing blank line and a missing or wrong `Content-Length`; the delimiter decides where a part ends (section 5.2 here).
- Amends:
  - **ADR 0002 section 4** ("Do not use the cloud-password API"; "do not store the cloud password"): owner ruling 2026-11-28 and
    decision D3 override it. A vendor cloud account the user opts into is allowed (section 7 here). Section 2 of ADR 0002 ("Enable the
    HTTP API only through the approve/revert flow") is made exact by section 9 here.
  - **ADR 0006 section 10** ("Access"): the service may now **write** vault entries, but only the `vendor:` id family of section 7
    here, **and one more entry, `service:camera-fp-key`** (a `secret` whose value is 64 lowercase hex characters, the encoding of 32 random
    bytes; the key of the camera fingerprints, 9.5 and 5.4), created by `serve` **only when the entry is absent** (never overwritten, never
    created by the CLI), under the per-service lock of 7.3. The `vendor:` entries are written through admin-only routes. The CLI rules of
    ADR 0006 are unchanged.
  - **ADR 0004 section 8** (crate map): the adapter crates `baichuan`, `dahua` and `tapo` (ADR 0007 section 2 already names the first
    two) and their dependency edges (section 1 here).
  - **ADR 0002 section 2, Decision ("Do not link neolink (AGPL); use it as protocol reference") and risk 8**: the "protocol reference"
    wording is **withdrawn**. The Baichuan code is **clean-room** (section 5.1 here): neolink's source is not read **by the implementer** (the researcher's sources are widened: section 5.1, amendment by #762); the implementer works from the public-source note `docs/protocols/baichuan.md` (#316). Done in ADR 0002's
    back-reference and in its Decision line.
  - **ADR 0016 section 4** (outbound clients): for **one** connector only, the camera **enrolment** connector (section 6), which accepts any
    end-entity certificate but still verifies the handshake signature against the leaf it shows. ADR 0016 section 4a (the pinned probe) is
    unchanged, and the pinned connector keeps its TLS 1.3 only rule unless a recorded measurement says otherwise (section 6.2).
- **Amended by #316 (2026-12-20, owner ruling on #316):** section 5.1's input rule (below), the Baichuan row of 1 and 4.1, crypto items 25
  and 30 of 4.4, and the message subset, limits, liveness and configurator rules of 5.1. Each amended place says "Amended by #316". The
  protocol facts are in `docs/protocols/baichuan.md` (the note) and what is implemented is in `docs/drivers/wardenlens-baichuan.md`.
- **Amended by #318** (controller rulings of 2026-12-23): section 1 (`secrecy`, `zeroize` and `thiserror` for `dahua`, **requested**, not yet approved) and
  section 5.2 (read-idle instead of the liveness request, Basic behind the camera's opt-in, 403 as a refusal, unconfirmed logins).
- **Amended by #317:** section 1 (`secrecy`) and section 5.1 (which login answers are refusals, and how often a login is sent).
- **Amended by #783:** section 3.2 (one event session per camera) and section 5.4 (the refusals are kept in memory for now, and until another
  credential is accepted).
- **Amended by #784:** sections 3.2 and 5.4 (the same for Dahua, where its port and channel come from, and one login guard per host) and section 5.1 (a denied
  connection is tried again every 15 minutes, for both).
- **Amended by #574** (open findings of the last review of #278): sections 3.2, 4.4, 5.4, 8, 9.1 to 9.6 and 11, and open risks 10, 11, 14, 16 and 18.
  The largest: a change supersedes the `applied` row of its camera and feature whatever its id, and an index allows only one; an old `failed`
  change cannot be recovered until every one applied after it is reverted; T8 freezes the whole change, T9 to T12 guard the inserts; a refusal whose
  fingerprint cannot be checked counts as equal.
- **Amended by #418:** section 9.3 (which journal errors are tried again and which wait for the next start-up) and the 9.3a table.
- Fills in ADR 0009 section 6.2 (the row "camera-change and vendor-account routes (ADR 0012)": section 10 here lists
  them; the row's single CSRF `Always` is read as `Always` on unsafe methods and `Never` on `GET`, as ADR 0009's own rows for `GET` do) **and
  amends one line of ADR 0009**: the `tls12` remark of its Owner action 1 (the Tapo client needs `tls12`) is superseded by section 6.2 here
  (TLS 1.3 only unless a recorded measurement says otherwise; the cargo feature stays for that case).
  ADR 0016 section 5 is **extended** (inventory rows 24 to 32, section 4.4 here); ADR 0016 section 4 is **amended** (above). Every
  back-reference in the other ADRs says the same (ADR 0002, 0004, 0006, 0009 and 0016 headers; ADR 0009's `tls12` line 1105 and its header).
- Defers to: ADR 0013 (#279, merged by #538: the staging rules of section 11 and which cameras are restreamed; open risk 11), ADR 0014 (operating modes
  and the egress connector port, #345, merged: section 8 states what this ADR needs from it and nothing more).
- Cross-referenced by ADR 0014 (#345, merged after this ADR): section 8 here is answered by ADR 0014 sections 2.2 (row E8), 4 (the `Connector` port; E1 to E4 are met by 4.2 and 4.3) and 5 (`409 {"error":"mode_forbids"}` is confirmed). Where the names differ, ADR 0014 wins, as section 8 says.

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
| neolink is AGPL-3.0: clean-room only. **Amended by #316 (owner ruling 2026-12-20 on #316):** facts from any public source, no code copied, the implementer works from the researcher's note only. | section 5.1 |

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
| `baichuan` | Baichuan client: login, subscribe, push parse (`SignalSource`), service-port read and write (`CameraConfigurator`); written clean-room (5.1) | core | `aws-lc-rs`, `md-5`, `quick-xml`, `zeroize`, `thiserror`, `tokio`, `bytes` (**no `getrandom`**: the protocol has no client nonce, 4.4 item 30). **Amended by #316:** the codec crate built by #316 is pure and holds the first four and `thiserror`; the `core`, `tokio` and `bytes` edges arrive with the session layer (#317). **Amended by #317:** `secrecy` too, already a workspace dependency: core's `Credential` holds the password as a `SecretString` |
| `dahua` | CGI `eventManager` long-poll with HTTP Digest (`SignalSource`); `configManager` reads (no writes in this ADR) | core | `aws-lc-rs`, `md-5`, `hyper`, `hyper-util`, `http-body-util`, `tokio`, `getrandom`. **Amended by #318:** `secrecy` (core's `Credential` holds the password as a `SecretString`), `zeroize` (wipes what is derived from it) and `thiserror`: **requested**, the owner has not approved these direct edges yet; all three are in `Cargo.lock` already |
| `tapo` | Tapo local API client over HTTPS (`CameraConfigurator`, device-state read); **no event source** (events stay ONVIF PullPoint, ADR 0002 section 4) | core, **`tls`** | `aws-lc-rs`, `md-5`, `hyper`, `hyper-util`, `http-body-util`, `serde_json`, `tokio`, `getrandom` |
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
| a camera that is **restreamed, not driven** (ADR 0013 Decision 4: in staging, every camera that is not in `restream.direct`) | `plan_drivers` takes a `restreamed: bool` input and returns **no drivers** for such a camera; ADR 0013 decides what makes a camera restreamed, this ADR only fixes that the input exists and wins over the table above |

**Amended by #783: one event session per camera.** An entry that lists more than one event channel gets one source: the vendor's
own channel first, ONVIF as the fallback (ADR 0002, Decision), also when the vendor channel's protocol has no port in the entry.
The decision is `event_channel` in `cli` until `plan_drivers` exists.
**Amended by #784:** a vendor channel needs a port in the entry, for `dahua_cgi` too; of two vendor channels with a port Baichuan comes first.
The Dahua channel is `channel=N` of the camera's main stream path, else of the entry's first RTSP path, minus 1 (an inference: driver doc,
"In `serve`"); without one the camera gets no event source.

**3.3 Catalogue tests (TEST-9, in core; they fail the gate):** (a) every `EventSource` of every entry has its protocol in the entry;
(b) an entry has **at most one** vendor-native protocol; (c) every `configurable` feature is implemented by that protocol's driver
(a table `DriverKind -> [ConfigFeature]`, an exhaustive `match`, so a new feature does not compile until a driver or "none" is named);
(d) `tapo_https` requires a `[[protocols]]` port; (e) an entry for a `Tapo` configurator names `person`/`motion` events on `onvif`
only. Today's four entries pass (a) to (e) by inspection; the tests make it permanent.

**3.4 Connection budget.** Per camera: **one** event session per vendor channel (as ADR 0002 section 5 and ADR 0007) and **at most one**
short-lived **auxiliary** session at a time (opened per operation, closed after, never held): a configurator operation (Baichuan, Tapo), the
Dahua liveness request (5.2) or a Dahua `configManager` read. The auxiliary slot is **one lock per camera**, so these never overlap: a
vendor driver adds at most **2** concurrent sessions on a camera, and a configurator or read operation waits (up to 15 s, then
`unreachable`) while the liveness request holds it. **A liveness request that cannot take the lock is skipped, not counted as a failure** (the
lock is held by an operation that is itself proof the camera answers); only a liveness request that ran and failed counts. Whether a cheap SoC tolerates
that next to RTSP main, sub and a live session is **not measured here** (ADR 0002 risk 4); the implementing tasks measure it on a camera
the owner lends and record it.
**Amended by ADR 0022 (#948):** controls (turning, light, settings written directly) go over the open event session and never take the auxiliary slot; a move and a
change of section 9 exclude each other (ADR 0022 section 2).

### 4. Cryptography and crates (SEC-7)

**4.1 What each driver needs** (primitive set only; byte layouts in 5):

| driver | primitives | provider |
|---|---|---|
| baichuan | MD5 (login digest), AES-128 in CFB128 (body encryption), a fixed-key XOR (no library). **Amended by #316:** the note establishes the facts (note 5.2, 5.3, 6.2): the IV is the fixed 16 ASCII bytes `0123456789abcdef`, restarted for every segment; the key is the first 16 upper-case hex characters of `MD5(nonce "-" password)` as ASCII; the login digests are `MD5(name + nonce)` and `MD5(password + nonce)`, upper-case hex cut to 31 characters; the XOR key is 8 fixed bytes offset by the header's channel byte; login messages are always XOR | `md-5`; `aws-lc-rs` `cipher` (`EncryptingKey::cfb128`, `DecryptingKey::cfb128`, `less_safe_encrypt` with an explicit IV); `zeroize` wipes the key and digest buffers |
| dahua | MD5 and SHA-256 (RFC 7616 Digest), a client nonce | `md-5`; `aws-lc-rs` `digest::SHA256`; `getrandom` |
| tapo | MD5, SHA-256, SHA-1 (the camera's hashed-password steps), AES-128-CBC with PKCS#7 (the encrypted channel) | `md-5`; `aws-lc-rs` `digest` and `cipher::PaddedBlockEncryptingKey::cbc_pkcs7`; `getrandom` |

**4.1a Features and `getrandom` (SEC-7).** The direct `aws-lc-rs` edges use `default-features = false` and **only** the features the code needs;
the implementing task writes the minimal list from `cargo tree -e features` and records it (the prototype of M1 used the crate's defaults, so
the minimal list is **not measured**; **#318:** `dahua` needs `aws-lc-sys` only; the lock already unifies whatever `rustls` selects, and the ADR 0016 section 7 build pins apply to every
edge). `getrandom` is the **same version the `onvif` crate uses (`0.4.3`)**, `default-features = false`; no second version is added.

**4.2 Candidates** (versions from the offline registry cache; licence from `cargo info --offline`; "locked" is `Cargo.lock` of `855b8ee`):

| crate | version | licence | in `Cargo.lock` | use | verdict |
|---|---|---|---|---|---|
| `aws-lc-rs` | 1.19.0 | ISC AND (Apache-2.0 OR ISC) | **yes** (ADR 0016, approved 2026-12-04) | AES-CFB128, AES-CBC, SHA-1/256, HMAC | **use** (new direct edges from the 3 crates, no new lock entry) |
| `aws-lc-sys` | 0.47.0 | `ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0)` (copied from ADR 0016 section 7, which also records the file-level breakdown) | **yes** | the library underneath | unchanged; the `AWS_LC_SYS_USE_SYSTEM` pins of ADR 0016 section 7 cover these crates too |
| `md-5` | 0.10.6 (latest 0.11.0) | MIT OR Apache-2.0 | **yes** (through `http-auth`, `retina`) | MD5 only (`aws-lc-rs` 1.19.0 has no MD5: `digest.rs` names none; M2) | **use** (a new direct edge; the version already in the lock) |
| `sha2` / `sha1` | 0.11.1 / 0.11.0 | MIT OR Apache-2.0 | yes | alternative for SHA-256 / SHA-1 | not used here: one library for hashes and AES |
| `aes` / `cfb-mode` | 0.8.4 / 0.8.2 | MIT OR Apache-2.0 | **no** | Option B | not adopted (fall-back) |
| `hmac` | 0.13.0 | MIT OR Apache-2.0 | **no** | not needed (no vendor uses HMAC) | not adopted |
| `rsa` | cached advisory `RUSTSEC-2023-0071` lists `>= 0.10.0` patched | | **no** | an RSA-1024 handshake, if a camera needs it (4.3) | not adopted; open risk 4 |
| `quick-xml` | 0.42.0 | MIT | yes (`onvif`) | Baichuan XML | use, under the `onvif` limits (5.1) |
| `hyper` / `hyper-util` / `http-body-util` | 1.12.0 / 0.1.21 / 0.1.5 | MIT | yes | Dahua and Tapo HTTP | use |
| `serde_json` | 1.0.154 | MIT OR Apache-2.0 | yes | Tapo JSON, journal values | use |
| `getrandom` | 0.4.3 (the version `onvif` uses; `Cargo.lock` also holds 0.2.17 and 0.3.4, not used here) | MIT OR Apache-2.0 (`cargo info --offline getrandom@0.4.3`) | yes | client nonces (row 29; row 30 is withdrawn by #316) in the vendor crates only (the 32-byte fingerprint key of 9.5 uses `aws_lc_rs::rand::fill` from `cli`, no `getrandom` edge there) | use (a new direct edge, `default-features = false`) |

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
| 24 | `baichuan` login | MD5 digest of the camera's credentials and a camera nonce | 128-bit | **classical and weak**, a protocol fixed by the camera, over plaintext TCP on the LAN; **a LAN impersonator who chooses the nonce can mount an offline dictionary attack on the camera password** from one captured response (as for item 15) | residual (like item 15); a strong camera password is the only mitigation |
| 25 | `baichuan` body | AES-128-CFB128 with the fixed IV `0123456789abcdef` restarted per segment, key = first 16 upper-hex characters of `MD5(nonce "-" password)` as ASCII; or the 8-byte fixed-key XOR (note 5.2, 5.3). **Amended by #316** | 128-bit key | classical; the IV is a protocol constant, **not our choice**, so equal plaintext prefixes give equal ciphertext prefixes and every body starts with a known declaration; the key depends only on the password and a nonce sent in the clear (XOR is a scrambler, no confidentiality) | residual |
| 26 | `dahua` | HTTP Digest, MD5 and SHA-256 (RFC 7616), `qop=auth` only (**amended by #318:** and, only with the camera's opt-in, Basic, which has no cryptography at all) | 128 / 256-bit | classical; on plaintext HTTP the responses are replayable per nonce, **and a LAN impersonator that issues the challenge can mount an offline dictionary attack on the camera password** (a chosen nonce) | residual; SHA-256 preferred when offered (5.2); a strong camera password |
| 27 | `tapo` | SHA-256, SHA-1, MD5, AES-128-CBC over TLS | 128 / 256-bit | classical; **inside** the pinned TLS of section 6 | residual |
| 28 | `tapo` TLS | pinned-leaf client, ADR 0016 provider and groups | | hybrid offered, classical accepted (ADR 0016 section 2) | none |
| 29 | `dahua`, `tapo` | `getrandom::fill` client nonce, 16 bytes | | n/a | none |
| 30 | `baichuan` | **withdrawn by #316**: the protocol has no client nonce (note 5.3); the camera alone supplies the nonce. The number is kept so the references to it stay valid | | n/a | none |
| 31 | `cli` fingerprints of a camera's host and credential, and the id of their key (9.5, 5.4) | HMAC-SHA256 (`aws_lc_rs::hmac`), one domain label each | 256-bit key and output | adequate | none |
| 32 | `cli` generation of `service:camera-fp-key` (9.5) | `aws_lc_rs::rand::fill` | 32 bytes | adequate (random bytes of the library) | none |

Of rows 31 and 32 the code has the credential fingerprint only, with a key that lives in memory (5.4, #783). **Amended by #574.**

### 5. Protocol subsets and limits

**5.1 Baichuan (`wardenlens-baichuan`).**

- **Clean-room (owner ruling).** The implementer **must not open or copy the neolink source, its tests or its patches**
  (`spikes/s1-cameras/baichuan-probe/neolink-debug.patch` is neolink code: do not read it either). The first deliverable of the crate's
  task is a protocol note `docs/protocols/baichuan.md` (no site data, synthetic values) written from (a) **only facts observed on the wire**: this ADR's text is
  *not* an input, and **ADR 0002's Baichuan statements are not inputs either where they were produced with `neolink_core` or attributed to neolink
  (its section 2: the tool paragraph, `MSG_ID_*` names, the `set_http` remark, the `AItype` remark; original rule, see the #762 amendment below)**; (b) Reolink's own published material, and (c) **byte captures of the owner's cameras taken on the LAN with the owner's
  approval**; a layout that cannot be established that way is **a question to the owner (`BLOCKED`)**, not a reason to read neolink (original rule: under the #762 amendment below the researcher's sources are widened and ADR 0002 section 2 is a citable source, not an excluded one). This
  ADR fixes **no byte layout**: none is measured in this repository, and writing one from memory would be an unchecked claim.
- **Amended by #762 (owner ruling 2026-12-20, recorded on #316): researcher sources.** The ruling covers **all camera driver
  protocols**, not only Baichuan. It widens (a) to (c) above **for the researcher** ((a) wire observations and (c) owner captures still apply): a researcher may take protocol facts from any
  public material, AGPL projects included, facts only and never code, each fact with a citation and a confidence. The rule for the
  **implementer** is unchanged: it opens no source, follows no URL from the note and copies no code. Closed to the
  implementer: neolink's source (and any AGPL/GPL source) and the in-repo `spikes/s1-cameras/baichuan-probe/neolink-debug.patch`. ADR 0002's
  message ids and element names are wire identifiers, i.e. facts, and are not closed; the implementer may read all ADRs. Rules, roles and checklist: `.claude/skills/camera-driver-docs/SKILL.md`.
- **Amended by #316: the Baichuan note.** The researcher's note is `docs/protocols/baichuan.md`, each fact with a citation and a
  confidence. The implementer writes the codec from the note only and never opens neolink, `reolink_aio`, `@hertzg/reolink-api` or any
  other source, the note's URLs or `spikes/s1-cameras/**`. A layout the note does not establish is an open question of the note
  (`BLOCKED` to the controller, which re-dispatches the researcher), not a reason to go to a source and not a guess from memory. ADR
  0002's Baichuan statements remain hypotheses unless the note confirms them.
- **Message subset** (ids as ADR 0002 section 2 reports them; that tool was `neolink_core`, so the numbers are **hypotheses the captures must
  confirm**, not clean-room inputs (original rule; under the #762 amendment ADR 0002's ids are facts the researcher may cite, hypotheses until the note cites them)): 1 login, 31 motion subscribe, 33 motion push (read-only to us),
  37 get service ports, 36 set service ports. **Nothing else is sent.** A message id outside the set in a camera reply is ignored and
  counted; it never reaches a parser. **Amended by #316 (note 6, 7.6, 7.7):** the ids are now the note's (public-source
  facts with confidences). Also sent: message 93, the keep-alive (a header-only request), and message 2, a logout in the form without
  any user name or password (`<LoginUser><userVer>1</userVer></LoginUser>`; the form that carries the credentials is never built). An
  id outside the set is framed and its body skipped without decrypting it. **Amended by ADR 0022 (#948):** more messages are sent and read; the list
  is in ADR 0022 section 1. Message 58 is never built.
- **Events:** `SignalSource` on the `Baichuan` channel: MSG 33, **hypothesis to confirm from captures** (element names such as
  `AlarmEventList/AlarmEvent`, `status` values `MD`/`none`, `AItype` and `timeStamp` come from ADR 0002 section 2, which was produced with
  `neolink_core`, so they are **not facts and not clean-room inputs** (original rule; under the #762 amendment ADR 0002's ids are facts the researcher may cite, hypotheses until the note cites them); **amended by #316**: the note, 7.3, records these names with their confidences,
  `status` values other than `MD`/`none` are kept as counted `Other` tokens, and the meaning and epoch of `timeStamp` are open, note Q6,
  so `Arrival` is stamped by the driver): a `status` of motion/none mapped to `Motion` active/inactive by ADR 0007
  section 7; an AI-type field, if the captures show one, is **parsed and ignored for events** until #78 answers (ADR 0002 risk 1); if the
  captures show the camera sends no time, `Arrival` is stamped by the driver (ADR 0007 section 3); the first push after `Connected` re-emits the current level (change detection reset on reconnect). The channel width, the fixed-table XOR and the IV are **protocol facts the note establishes**, not asserted by this ADR.
- **Limits (SEC-2; checked before any allocation):** header read exactly, **`body_len` over 256 KiB closes the session**
  (amended by #316 from 1 MiB: the largest message of the subset is a 100-channel message 33 push of about 24 KB, note 10.2, so 256 KiB is
  ten times that); before login completes, a body over **16 KiB** closes it (amended by #316 from 64 KiB: the largest pre-login message is the
  login reply, 1.6 to 3 KB, note 10.2, and 16 KiB is more than five times that); XML parsed with `quick-xml` with DOCTYPE and
  entities refused, depth **64**, **4,096** elements, text **4,096** bytes, attribute **256** bytes (the `onvif` `MAX_DEPTH`,
  `MAX_ELEMENTS`, `soap.rs` limits; one shared limits module is a follow-up, not a prerequisite); at most **64** frames per second are
  processed (the rest dropped and counted: a flooding camera cannot starve the executor). **Amended by #317:** once the login is accepted a
  dropped message 33 ends the session, because it may have been a stop.
- **Timeouts and liveness:** connect **3 s** (ADR 0002 section 5, tracked in #28), login reply **10 s**, an operation reply **10 s**.
  Pushes occur only on transitions (ADR 0002), so read-idle cannot tell quiet from dead: TCP keepalive **30 s idle, 10 s interval,
  3 probes**, plus a liveness exchange of **MSG 93** (the keep-alive; a header-only request answered with status 200, note 7.6) **about every 30 s**, the
  cadence the public clients use, with a 10 s reply deadline (amended by #316: it was MSG 37 every 60 s; how long a camera keeps an idle session
  is open, note Q8, and the session task #317 measures it on a camera the owner lends and may lengthen the interval); a failure emits `Lost` at once and reconnects
  with `Backoff::new(2 s, 30 s)` (core's `DEFAULT` is 2 s growing to 5 s, the ONVIF single-request contract for one-shot calls; this is
  a long-lived session with a different cap). Reconnect never stops except on a permanent error (credentials refused: no retry until the camera credential changes **as 5.4 detects it**
  or an admin asks; the retry would otherwise lock the account). **Amended by #784:** a denial of the connector ends the session but not the
  source: `serve` tries a new session every 15 minutes, for Baichuan and Dahua, because one wrong answer of a resolver is enough for a denial.
  The unconfirmed logins of the replaced sessions count on, so denials do not shorten the 15 minutes between such logins.
- **Amended by #317: refusals and unconfirmed logins.** Any answer to the login other than a 24-byte header with status 200 is
  "credentials refused", judged from the header alone; so is a status other than 200 on a message 1 that does not echo the request,
  if no echoed 200 follows (its header is enough). A login whose write started and that got neither is **unconfirmed**. It does not
  end the source, but it slows it down: from the third in a row on, at least **15 minutes** pass before the next login. The count goes up before the first byte is written
  and only a 200 resets it. In addition at most **4 logins in any 60 s** are sent, accepted ones included (the budget of 5.3). The 3 and
  the 15 minutes are our choice: no source gives the camera's lock-out threshold.
- **Configurator** (message numbers and XML element names here are **hypotheses from ADR 0002 section 2, to be confirmed or replaced by the
  protocol note** (original rule; under the #762 amendment ADR 0002's ids are facts the researcher may cite, hypotheses until the note cites them)): `read(ServicePorts)` is MSG 37; `write` is MSG 36 carrying the port-settings XML for the services in `Service` (ADR 0002
  section 2 reports an http port and an `enable` flag; whether `https`, `rtsp`, `rtmp`, `onvif` are read by the same message is for the note). `raw` is the
  XML body the camera returned for the setting, **re-parsed through the same bounded parser** before it is ever written back.
  **Amended by #316 (note 7.4, Q7):** the typed `ServicePorts` value models the six service elements of the note; **an unmodelled element is
  ignored and counted (`unmodelled_elements`), it does not fail the read with `UnsupportedFirmware`** (no source shows that real replies are
  limited to the six, so failing would make a model with a seventh element unusable). The typed value therefore does not cover the whole body,
  and the stale and drift comparisons of 9.3 **compare the raw decrypted bodies** (the digest of the bytes the camera returned), not the typed
  value. A write sends only the one element it changes (the whole element as read, note 7.5), so an ignored element is never written back. A
  port outside 0 to 65535, an `enable` that is not 0 or 1 and a repeated element are still typed errors.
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
  **Amended by #282 (controller ruling on note Q4; the words above are kept):** the **delimiter is authoritative** for where a part ends and
  `Content-Length` is optional. A part whose headers lack the blank line is accepted (the header block ends at the first line that is not a
  `Name: value` line, and that search never crosses the next delimiter). A `Content-Length` that disagrees with the delimiter-delimited body
  is **counted** (`Stats::length_mismatches`), no longer fatal, and the delimiter-delimited body is used. The one exception is the
  early emit: a part is emitted before its delimiter only when its `Content-Length` bytes have arrived **and the byte right after them
  is a line end** (CRLF or LF; a lone CR waits for one more byte), because the camera sends nothing after a body until the next part
  and the event would otherwise wait for it. If the byte after the counted bytes is anything else the length is wrong: no early emit,
  the part ends at the delimiter, its delimiter-delimited body is used and the mismatch is counted. A length that happens to end at a
  line end inside a longer body still cuts that body there (the part is emitted at that line end, the rest is skipped and counted):
  firmware that sends such a length is not told apart from a correct one. One delimiter rule applies in every parser state: a line that
  is exactly `--b` or `-- b` (optionally closed by `--`) is a delimiter, a line that starts with those bytes and goes on
  (`--bX`, `--b--X`, `--b `) is a `MalformedDelimiter` error, anything else is text. The cap is unchanged: a part body larger than **8 KiB**, found by the delimiter or claimed by
  `Content-Length`, a missing boundary, a non-numeric or duplicate `Content-Length` and a non-`text/plain` part still close the stream and reconnect.
  Accepted forms: `--b`, `-- b`, LF-only line ends. Driver doc: `docs/drivers/wardenlens-dahua.md`.
- **Liveness:** `heartbeat=` is not honoured (ADR 0002 risk 3), a quiet scene held 330 s with no event, so read-idle is not a signal.
  TCP keepalive **30/10/3** plus **one** short request `GET /cgi-bin/magicBox.cgi?action=getSystemInfo` every **60 s** (5 s timeout,
  one connection, the second budget slot of 3.4): **two consecutive failures** emit `Lost` and reconnect. A refusal (above) ends the
  session as `CredentialsRefused`: **no retry until the camera credential changes (detected as 5.4 defines) or an admin asks (5.4)**. **The limiter counts failed
  authentications only** (a response computed from a fresh challenge that earned a `401`): challenges, the challenge-less first request,
  `stale=true` re-answers, the liveness connection and successful reconnects **do not count**, so event reconnects are never throttled by it.
  The budget is **one failed authentication per camera-credential fingerprint** (5.4: the first stops the driver, which is also the
  lock-out protection; a change of the fingerprint or an admin retry resets it). `credential_rev` belongs to vendor accounts (7.1) and is **not** used here.
- **Amended by #318 (controller rulings of 2026-12-23; the words above are kept):**
  - **Liveness.** The connection is dead **10 minutes after the last received byte**: the first expiry emits `Lost` and reconnects. The
    quiet scene of 330 s is below that. The `getSystemInfo` request and the auxiliary lock of 3.4 are **not built by #318**; #794
    decides about them. TCP keepalive belongs to the egress adapter (#787). Cost: a motion in progress at the expiry closes as
    `source_lost`, and until #787 a dead host can take 10 minutes to notice.
  - **Basic.** "Never answered" means: not without the camera's opt-in (ADR 0002 item 15, default off). A challenge that offers a Digest,
    even one this driver cannot answer, is never answered with Basic, and neither is a header that is malformed or cannot be read to
    its end (it may hide a Digest). With the opt-in off, a Basic-only camera gives a typed error, no
    credential is sent, it is no refusal, and the retries keep the backoff.
  - **Refusal.** A **403** to a request that carried the credential is a refusal like a 401 (note 10.2, Q8: a document says 403 for a wrong
    digest). A 403 before any credential was sent is not. A `stale=true` with the nonce that was just answered is a refusal too.
  - **Unconfirmed logins.** A request with the credential that got neither a 200 nor a refusal (closed, timed out, another status) does not
    end the source. At most **2** in a row go out quickly: from the second on, at least **15 minutes** pass before the next one. That stays
    below a camera policy of 3 failed attempts in 30 s (note 10.5); 5.1 keeps its own number. Every request with the credential counts,
    before its first byte is written, the answer to a `stale=true` too: if that answer would be a third one, it is not sent and the
    attempt fails without being a refusal. Only a 200 to the credential resets the count. Accepted logins are not limited, but the
    backoff (2 s to 30 s) starts over only after a stream that stayed up for **30 s**, not on the 200. The credential is looked up before
    the attempt begins, so a lookup that is dropped with `next` counts as neither a login nor a failure.
  - **Parts.** More than 256 parts in a second end the connection: a part that is not processed might be a stop.
  - **Same connection.** The answer to a challenge goes out on the connection the challenge came on if the camera keeps it open, else on a
    new connection (a new request to the connector).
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
- **Sessions and the login budget (ADR 0002 section 4: "account lockout risk"; the change flow of 9.3 needs more than one login a minute):**
  **one session per operation**: a *propose* is one session (login, read, close); an *apply* is one session (login, re-read, write,
  read-backs, close); a *revert* likewise. The per-camera **login budget is 4 logins in any 60 s** (a sliding window, counted by the driver
  for the account and camera, **and it counts every login of any cause**): propose plus apply is 2, a revert a third, one spare.
  **Two more causes of login are inside the same window, not exempt from it:** (a) **read-back reconnects** in the verification window of 9.3
  step 5 (up to `change_verify_deadline_secs`, 120 s, when the camera reboots): each reconnect is a new login that takes a slot, and a
  reconnect that finds no slot **waits for one up to the remaining deadline** (`vendor_rate_limited` does not apply after the CAS: the end of
  the deadline is `failed(verify_timeout)`), so at most 4 logins in any 60 s even in a reboot; (b) **device-state reads** (health) use one
  login each, are taken **at most once per 300 s per camera** and **only when the window holds at most 2 logins**, so they never use the
  slots a propose, apply or revert needs. Test obligations (fake camera and injected clock): a 120 s reboot with reconnects never shows 5
  logins in any 60 s window; a device-state read is deferred while 3 logins are in the window. An operation the budget would exceed **waits up to 20 s**
  for a slot and otherwise fails with `vendor_rate_limited` (HTTP `429` with `Retry-After`, retryable) **before the apply's CAS and before any
  write** (9.3 step 2). A response meaning
  "credentials refused" (the camera's own lock-out counter is the risk, so this part is unchanged) makes the session **permanent-failed** (`CredentialsRefused`) until the account's `credential_rev` (7.1) changes or
  an admin asks for a retry (the route of 5.4); no automatic retry loop on a refusal, ever. Transient failures (timeout, reset) retry with `Backoff` (base 5 s,
  cap 60 s).
- **Limits:** response body at most **256 KiB**; JSON depth **16** (`serde_json` with a depth guard, not the default recursion limit
  alone); header block 16 KiB; every string field bounded **256** bytes; unknown fields ignored, never reflected. Connect **3 s**, request
  **10 s**.
- **Credential:** the vendor account's credential (section 7) read through `VendorCredentials` at login time only, `Purpose` `local_api`.

**5.4 Camera-credential change detection and the driver retry (Baichuan and Dahua use the camera's own credential, `cam:<id>:credential`,
which has no revision; `vendor_accounts.credential_rev` is for vendor accounts only).**

- **Fingerprint.** At **every (re)connect attempt** of a Baichuan or Dahua session, before any byte is sent, `serve` computes
  `cred_fp = HMAC-SHA256(key, "wl-camera-cred-v1" || 0x00 || len(user) as u32 BE || user || len(password) as u32 BE || password)` over the
  credential value **passed to the driver for that attempt** (exactly what would be sent), with the key of 9.5 (`service:camera-fp-key`; the
  domain label separates it from the host fingerprint). The index holds the keyed hash only, never the value.
- **State.** Index table `camera_driver_refusals (camera_id TEXT NOT NULL REFERENCES cameras (id) ON DELETE CASCADE, driver INTEGER NOT NULL
  CHECK (driver BETWEEN 1 AND 255), cred_fp BLOB NOT NULL CHECK (length(cred_fp) = 32), key_id BLOB NOT NULL CHECK (length(key_id) = 32), refused_at_ms INTEGER
  NOT NULL, PRIMARY KEY (camera_id, driver, cred_fp)) STRICT`: one row per refused fingerprint, at most **8** per camera, the oldest goes first (as #783 below;
  with one row per driver a second refusal would free the first credential). A session that ends as `CredentialsRefused` writes the
  fingerprint of the refused credential and `key_id = HMAC-SHA256(key, "wl-camera-fp-key-id-v1")`, which names the key without revealing it.
- **A refusal of another key counts as equal (#574).** While the camera has a row whose `key_id` is not that of the current key, that row cannot be checked, so it is treated as
  a match: **no connection, no byte**, whatever the credential, until the admin retry below. Otherwise a new key would turn every refusal
  into "the credential changed": a staging service with a copy of the production index and its own vault would send refused credentials to
  production's cameras and feed their lock-out. Test (with the table): a copy of an index with a refusal and a fresh vault: a fake camera counts zero
  connections and bytes over 10 ticks and a restart; after the retry, exactly one authentication.
- **Rule at each attempt.** No row: proceed. A row of another key: above. A row whose `cred_fp` **equals** the current one: **no connection, no
  byte** (health `credentials_refused`). Rows that all **differ** (the credential changed): proceed with **one** authentication (the lock-out budget of 5.2
  and 5.1 starts again); the rows stay until the camera has accepted another credential (#783). An **absent** key is created once by `serve` (9.5, under the 7.3 lock); an **unreadable vault or a malformed value** (not 64 lowercase hex) is the
  typed error `FingerprintKeyUnavailable`: the driver does not start (fail closed) and the entry is never overwritten (tests in 9.5).
- **Admin retry.** `POST /api/v1/cameras/{id}/driver-retry` (`Admin`, CSRF `Always`, empty body; section 10) deletes the camera's refusal
  rows (and asks a Tapo session to retry once); at most one per camera per 60 s (`429 retry_too_soon`); `200 {"cleared":n}`. It permits **one**
  authentication; if that is refused too, the row is written again.
- **Test obligations (fake camera, injected clock, multi-tick):** after a refusal, 10 reconnect ticks with the same credential send **zero
  bytes**; a changed credential gives exactly one new attempt; after a second credential was refused too, going back to the first sends
  zero bytes; a ninth refusal removes the oldest row only; the retry route resets the budget and a second retry within 60 s is `429`; the
  refusal survives a restart (it is a row); deleting the camera removes its rows (cascade); a mutation that forces the comparison "equal" or
  "different" fails one of these; the index and every log are scanned for the seeded password and user name.
- **Amended by #783 (Baichuan in `serve`) and #784 (Dahua, the same).** The rule at each attempt is in force with this fingerprint, but the table, the vault key
  and the admin route do not exist yet (#324): the refused fingerprints and a random key live in memory. So a refusal does **not**
  survive a restart of the service: each start may send a refused credential **once**. The table and the key replace that (#792).
  **A row that differs is not deleted at the attempt** (this replaces that part of the rule above): a refused credential is not sent
  again until the camera has **accepted** another one, that is, answered its login and its subscription with 200. A credential that
  was stored but never reached the camera, or was refused too, frees no earlier one. At most **8** refused fingerprints are kept per
  camera, and the oldest goes first, so the table needs a row per refused fingerprint, not one per camera and driver. Without a key
  (no random bytes) no Baichuan or Dahua source is built; `serve` logs it and runs everything else.
- **Amended by #784: one login guard per host.** A camera or recorder locks a source address, whatever the channel, so the vendor sources of
  one stored host (equal as core's `Host`) and port share their logins, in `serve`'s supervision and not in the driver crates:
  - **One attempt at a time.** An attempt has the turn from before the credential is read until the source is connected or the attempt has
    failed, so no source sends a credential while another one's is unanswered. A source that is stopped, dropped or panics gives its turn up
    at once.
  - **Who is next** is decided when the turn is free and the wait below is over, not by the order of asking alone. A source has **priority**
    for its next 2 attempts after each connection; an attempt that does not connect uses one, a refused login ends it. A source with priority
    goes first, but after 2 such attempts in a row one without it does, if one waits. Of each kind the one whose latest attempt was the longest
    ago goes first, one that had none before all others, and of equal ones the first that asked. A source that waits does not hold the turn.
    An attempt is a turn in which a credential was given to the driver, whatever became of it.
  - **A turn without a credential** (none stored, unreadable, or held back as below) is no attempt: the source keeps its place and its
    priority, so a camera that waits for its re-check does not lose them by looking for a change. But it goes behind all others that
    wait until there was an attempt, because it would stay the oldest for good. Such a turn holds the host for as long as the lookup takes, at
    most 4 s (`LOOKUP_WAIT`). While the vault is busy each source takes such turns, nothing is sent, and nobody loses a place; sources
    without a credential delay a camera that has one by at most one lookup each before each attempt, 1 minute with 15 of them (the exception
    is the slow vault under "Residuals").
  - **A refused credential** is sent by no source of the host, with one exception, the **re-check**: a camera whose own latest login was
    accepted with that same credential may send it once more, 15 minutes (the wait of the driver) after the refusal at the earliest. It is one
    for the whole host, and one login, also where an attempt could send two. Accepted, the credential is free for the siblings, while the
    camera that was refused still does not send it. Refused, it is final for every source. An attempt without either answer uses the re-check
    up, also when it made no connection: the next one comes 15 minutes later at the earliest, and a camera whose login had no clear answer is
    not one that may do it any more, so each connected camera has at most one such login. So a changed password of a recorder with any number
    of connected channels costs at most **two** refused logins, 15 minutes apart. For each camera a refusal is over, as before, when the host has
    accepted another login of **that** camera after it. A source with another credential may try it, once, in its turn. The 8 fingerprints
    are kept per refused camera.
  - **Failed logins** are counted for the host, with the limit and the wait of the driver (Baichuan 3, Dahua 2, 15 minutes): those without a
    clear answer and the refused ones. The count outlives a driver that a denial replaced. An accepted login ends it once its source is
    connected, and the others go on without a wait. The refusals of a camera, and what it had sent without an answer before them, do not
    count for that camera itself: its changed credential does not wait for them. An attempt that was cut off counts as if it had sent its
    credential.
  - **What the siblings cost.** With N siblings on the host, besides the attempt under way:
    - A camera **without priority** waits for at most **3N + 2** attempts (the exceptions are below): each sibling goes before it at most once
      without priority, and at most 2 attempts with priority fit before, between and after those. Siblings that never connect have no
      priority: **N** attempts. An attempt that hangs takes 10 s (the driver's reply timeout; the sum of the steps when each is answered just
      in time), and from the limit on there is a wait of 15 minutes before each, and one more before the camera's own login. The table is the
      time until that login:

      | siblings | all dead, no wait | all dead, a wait before each | upper bound, no wait | upper bound, a wait before each |
      |---|---|---|---|---|
      | 4 | 40 s | 76 minutes | 2.3 minutes | 3.8 hours |
      | 15 | 2.5 minutes | 4.0 hours | 7.8 minutes | 12.1 hours |

      The last column is not reached: every login that connects ends the wait. After a start the first logins do not wait, so a camera
      that is new with 4 dead siblings connects after 31 minutes (Baichuan) or 46 minutes (Dahua), with 15 after 3.3 or 3.5 hours.
    - A camera **with priority** waits for at most **K + K/2 + 1** attempts (K/2 rounded down), K being the siblings with priority whose latest
      attempt was before its own. So a camera that was connected, next to any number of siblings that never connect, waits for the attempt under
      way and one wait of 15 minutes; and when its own first login gets no answer either, for one more wait.
    - With priority it is more only: by one attempt and its wait when 2 attempts with priority have just gone before a sibling without; by
      those of the K siblings; and when 2 attempts of the camera itself did not connect, which leaves it without priority.
    - **Exceptions for every camera**, with priority or without:
      - **A refused sibling whose stored credential was changed** may ask while the others are held by the wait of the host, because its own
        refusals do not slow it. Its attempts during that wait are in neither bound: when they fail before the login they follow each other
        after its retry delay only (37 in one wait were measured). Those send no login and do not make the wait longer. A login of it that is
        refused or gets no answer starts the wait again; the unanswered ones stop at the limit of the driver, and each further
        refusal needs another change of the credential.
      - A turn of the camera itself without a credential costs it one attempt more, or more than that with a slow vault ("Residuals").
      - Its credential was refused for a sibling (above).
      - The driver's own wait after unanswered logins of the camera itself comes first: until it is over the camera does not stand in line.
  - **Residuals.** A login that is accepted while its source does not connect (no subscription) does not end the
    count of the siblings in every case. When every connected camera has used up its re-check without an answer, a credential that was refused
    wrongly stays held back until it changes or the service restarts. The Digest nonce count stays one per source (#318). Two names of
    one host are two hosts. The ONVIF and RTSP logins do not pass here.
    **A slow vault and many siblings without a usable credential:** a camera without priority that was tried before and then had a turn
    without a credential itself (one lookup over 4 s is enough) stands among those siblings until an attempt has ended, and they go first
    there, because they never had one. If there are so many, and each lookup takes so long (10 or more siblings and 3 to 4 s, by a model),
    that one of them always waits, the camera gets no turn for as long as the vault stays that slow. Nothing is sent meanwhile. Left to a
    follow-up ticket of #784.
- **Residual:** if the vault (and with it the key) is lost, each refused camera stays off until an admin retry, also when its credential was
  corrected (open risk 16).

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
   (`PUT .../tls-pin` with `"replace":true` and the old fingerprint in the body; **a `PUT` without `replace` over an existing pin is
   `409 pin_exists`, and with `replace` the posted `old_sha256` must equal the stored one, else `409 pin_old_mismatch`**; one test per case), whose confirmation text says that a changed certificate
   may mean the camera was reset **or that something else is answering at the camera's address**; it writes a journal line (who, old and new
   fingerprint, time). Because no password-derived byte is ever sent before the camera has proved knowledge of the secret (5.3), a wrongly
   pinned impostor receives no password hash.
4. **Store:** index table `camera_tls_pins (camera_id TEXT PRIMARY KEY REFERENCES cameras (id) ON DELETE CASCADE, sha256 BLOB NOT NULL CHECK (length(sha256) = 32), pinned_at_ms,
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
                               pub tls: bool, pub transport: Transport }                              // Transport::PinnedProofFirst | ProofFirst | Egress
  ```
  `name` is `[a-z][a-z0-9_]{0,31}`; `text` is at most 200 bytes of plain text the UI shows next to the checkbox, so **the consent text is
  in the descriptor, not in a UI component**. **Initial content:** `tapo`, `UserPassword`, one purpose `local_api` (`Network::Lan`: "Log in
  to this camera's local API with the account's credentials. Nothing leaves the local network."), `tls: true`, `transport: PinnedProofFirst` (the pinned connector of 6 **and** the proof-first handshake of 5.3), `egress: []`.
- A drift test (TEST-9) over `DESCRIPTORS`: unique `vendor`; every `name` and `vendor` in its charset; every `Cloud` purpose has a
  non-empty `egress` list of **exact** lower-case host names (no wildcard, no IP literal, no scheme); a `Lan`-only descriptor has an empty
  list; `text` within 200 bytes and free of control characters; every purpose that makes a driver read a vault credential obeys one decidable rule on the descriptor
  alone, **unconditional and with no fact outside the descriptor**: `Lan` and `tls == true` requires `PinnedProofFirst` (the pin alone does
  not authenticate a first-use certificate, 6.3, and a LAN camera's certificate is never assumed to be trusted by name); `Lan` and `tls ==
  false` requires `ProofFirst` (a plain protocol sends nothing password-derived before the peer's proof, 5.3); `Lan` with `Egress` is
  refused; `Cloud` requires `tls == true` and `Egress`. The test **enumerates every cell of `Network` x `tls` x `Transport` (2 x 2 x 3 = 12)
  and asserts that exactly these three are allowed: (Lan, true, PinnedProofFirst), (Lan, false, ProofFirst), (Cloud, true, Egress)**; a
  purpose in any other cell is a drift-test failure; the test needs no knowledge of the driver.

**7.2 Storage (no new storage for a new driver).**

| what | where | shape |
|---|---|---|
| the credential | **vault** (ADR 0006), `credential` kind for `UserPassword`, `secret` kind for `Token` | id `vendor:<vendor>:<label>:credential` or `...:secret` (matches ADR 0006 section 1's id charset; **the id never contains a value**: the vault's id rule (ADR 0006 section 1) refuses an id that contains the value, so an e-mail address used as a login name cannot appear in an id); value limits are ADR 0006's (4096 bytes per part; no NUL; user not empty) |
| the account's non-secret record | index `vendor_accounts` | below |
| the opt-ins | index `vendor_grants` | below |
| the recorded uses | index `vendor_uses` | below |
| the service's own in-flight writes | index `vendor_pending` | below |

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
CREATE TABLE vendor_pending (                                              -- a marker for a write the service started and has not finished
  vendor TEXT NOT NULL, account TEXT NOT NULL, op INTEGER NOT NULL CHECK (op IN (1, 2)),   -- 1 put, 2 delete
  started_at_ms INTEGER NOT NULL, PRIMARY KEY (vendor, account)) STRICT;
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

- `VendorAccountStore` (**all writes serialised under one per-service async lock, which also serialises the first-need creation of `service:camera-fp-key` (9.5)**, so the 32 and 8 count limits of 7.2 are checked and
  acted on atomically; a PUT and a DELETE of the same account, and two PUTs that would together exceed a limit, cannot interleave; **test
  obligation:** two concurrent PUTs at 31 accounts leave 32, a PUT racing a DELETE of the same account leaves either both or neither).
  `put(vendor, label, secret)`: under the lock, count check, **transaction 1** (insert the `vendor_pending` row, op 1), vault write,
  **transaction 2** (upsert the account row, `credential_rev` + 1, delete the pending row); the value is wrapped in `SecretString` from the
  request parser on and never `Debug`-printed. `delete`: under the lock, **transaction 1** (delete the account, grant and use rows by cascade
  and insert the pending row, op 2), vault removal, **transaction 2** (delete the pending row), then the driver is told. **The start-up
  sweep completes only what the service itself left mid-write, identified by a `vendor_pending` row**: op 1 with no account row removes the
  vault entry (the PUT never finished), op 2 removes the vault entry (the DELETE never finished); in both cases it deletes the marker and logs.
  **Op 1 with an existing account row** (a *replacing* PUT that crashed after the vault write: the sweep cannot know whether the vault holds
  the old or the new value) **leaves the vault entry, bumps `credential_rev` by 1 and deletes the marker in one transaction**, and logs "replace
  interrupted" (id and label only), so a driver waiting on the old revision logs in again with whatever the vault holds, instead of waiting
  for ever; one extra login attempt per such account is the accepted cost (a refused one then stops again by 5.3).
  **A `vendor:` vault entry with no account row and no pending row** (an operator's `vault set`, an index restored from backup, ADR 0005's
  rebuild) **is never deleted by the service**: it is logged once at start-up (id only) and left for an explicit admin action (the route or
  `vault rm`). Test obligations: a crash after each of the four steps of PUT (new and replacing) and of DELETE (kill points) leaves a consistent state after the
  sweep, and the replacing PUT's sweep bumps `credential_rev` exactly once; an operator-made entry survives a sweep. `list` is metadata only.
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

This ADR **states what it needs from ADR 0014 and nothing else**. Names are ADR 0014's; where it differs in naming, the
requirements below stand and ADR 0014 wins on names.

1. **Availability.** One pure core function `mode_permits_vendor_accounts(mode) -> bool`, an exhaustive `match` over ADR 0014's mode type
   (a new mode does not compile until decided, TEST-9): **true only for `full`**; an unknown or unreadable mode is **false** (fail closed).
2. **Where it is enforced (three places, each with a test):** the routes that **create, replace or opt in** (`PUT /api/v1/vendor-accounts/...`
   and `PUT /api/v1/cameras/{id}/vendor-grants/...`, the **real** paths of section 10; a prefix match on `/vendor-grants*` would match nothing)
   answer **`409 {"error":"mode_forbids"}`** (confirmed by ADR 0014 section 5); `VendorCredentials::credential` returns
   `VendorError::ModeForbids` **before it touches the vault** (so a route bug cannot leak a credential); and the `cli` driver registry does
   not start a driver whose descriptor purpose is granted (health `vendor_accounts: "disabled_by_mode"`, per camera `degraded:
   vendor_account_unavailable`). Accounts, grants and vault entries are **kept** (inert), not deleted, when the mode is not `full`. **`DELETE` of an account or a grant, and
   `GET` of the list (never a secret), work in every mode** (an owner who leaves `full` must still be able to remove a credential), and a
   test loops over every mode for those routes.
   **ONVIF events and camera changes that use the camera's own credential are not affected** by this rule; **a change whose driver needs a
   vendor account (Tapo) is affected when the mode is not `full`** (propose, apply **and revert**: 9.1 rule 5a).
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

> Amended by ADR 0022 (#948): tracking, home position, infrared, light mode and saved positions are written directly, on one press of an admin (ADR 0022 section 5). Everything else stays under this section.

**9.1 Refusal policy** (pure, core; each refusal a distinct typed error and HTTP code, each with a test; the table says which operation each
rule gates, **and the policy-table test enumerates every (rule, operation) cell**):

| # | rule | refusal | propose | apply | revert |
|---|---|---|---|---|---|
| 1 | `cameras.allow_changes` is true **or** the camera id is in `cameras.lent` (**staging can only use `lent`**, section 11) | `changes_disabled` (403) | yes | yes | **yes (owner-ruled, below)** |
| 2 | the principal is an admin (ADR 0009 route table: `Admin`, CSRF `Always`) | `forbidden` (403) | yes | yes | yes |
| 2a | the camera exists, and its **identity is unchanged** (9.5: host fingerprint and generation) | `camera_identity_changed` / `camera_replaced` (409) | yes | yes | yes |
| 3 | the model's catalogue entry lists the feature in `configurable` | `feature_not_configurable` (422) | yes | yes | **no** |
| 4 | the intent is allowed: `Service` has no `baichuan`; **disabling a service Wardenlens uses** for the camera (`rtsp`; `onvif` while an ONVIF source is planned) is refused; **an intent whose `after` equals `before` is refused** | `would_break_ingest` (422); `no_change` (422) | yes | yes (re-checked) | **no, by design (below)** |
| 5 | the driver exists and the camera's own credential resolves | `driver_unavailable` (503) | yes | yes | yes (a revert needs the driver) |
| 5a | **when the driver needs a vendor account (Tapo): the mode permits vendor accounts (8.1) and the grant exists (7.3)** | `mode_forbids`, `grant_missing` (409) | yes | yes | **yes (owner-ruled, below)** |
| 6 | fewer than **8 live proposals** (`proposed`, `expires_at_ms > now`; stale ones are expired lazily first), and the **rates** of 9.6 | `too_many_proposals` (429) | yes | **no** | **no** |
| 7 | the drift check of 9.3 (the camera still holds `after`) | `drifted` (409, failure code 8) | no | no | yes |

**Which rules gate a revert, and why.** A change that turned out harmful should be revertible, so a revert is not blocked by rules 3 or 6 (a
feature dropped from the catalogue, the proposal cap), and **not by rule 4**: a revert writes `before`, the value the camera held, which rule 4
forbade at propose only for a value that was not already there (a test: reverting a change whose `before` has `rtsp` disabled succeeds).
**Two rules do apply to a revert, both owner rulings, not open questions:**

- **Rule 1 (`allow_changes` / `lent`).** The plan rule is that staging never changes a camera unless it is explicitly lent, and a revert is a camera
  write. A revert on a camera that is **no longer lent (or with `allow_changes` off)** is refused with **`403 changes_disabled`**, **the
  change stays as it was (`applied`, or `failed` for a 9.3a recovery) and nothing is written**; **the remedy is to lend the camera again**
  (`cameras.lent`; in production also `allow_changes = true`), then revert. This is what stops a staging service, started from a copy of a production index,
  from reverting production changes. The UI shows the fixed message **"This change cannot be reverted now: changes are not enabled for this
  camera. Lend the camera again, or undo the setting on the camera itself."** Test cell: the policy-table test has the cell (rule 1, revert,
  not lent): refused, a fake camera receives no byte.
- **Rule 5a (the owner ruling of 2026-12-06, "Accept, refuse revert").** A revert through a driver that needs a vendor credential (Tapo)
  cannot read it outside `full` (owner ruling, 8.1) or after the grant or the account was deleted; it is refused with **`409 mode_forbids`**
  (mode not `full`) or **`409 grant_missing`** (grant or account gone), **the change stays `applied` and nothing is written**, and the UI
  shows the fixed message **"This change cannot be reverted now: it needs the vendor account, which is unavailable (the mode is not full, or
  the account or its opt-in was removed). Restore it, or undo the setting on the camera itself."** (open risk 15). A driver that uses only
  the camera's own credential (Baichuan) is never affected by 5a. Vendor credentials stay `full`-only.

Rules 2, 2a and 5 gate a revert too.

**9.2 States and transitions** (stable codes; a pure table in core, exhaustively tested including every illegal pair):

| code | state | enters from | by |
|---|---|---|---|
| 1 | `proposed` | (new) | `POST .../changes` (read-only on the camera: it reads `before`, computes `after` and the diff, writes the journal) |
| 2 | `applying` | `proposed` | `POST .../apply` (compare-and-set; written **before** the camera is touched) |
| 3 | `applied` | `applying`; **`superseded`, only by the exit of code 8** | the write succeeded **and the read-back equals `after`** (by `POST .../apply` **and by the start-up resolution of 9.3: every transition into `applied` supersedes the `applied` row of that camera and feature, code 8, in the same transaction**) |
| 4 | `reverting` | `applied`; **`failed`, only when `wrote = 1` (9.3a)** | `POST .../revert` |
| 5 | `reverted` | `reverting` | the write succeeded and the read-back equals `before` |
| 6 | `failed` | `applying`, `reverting`; `proposed` when the camera's generation changed (code 9) or its host fingerprint changed (code 11) at the CAS of 9.3 step 2 | any other end (failure code below) |
| 7 | `expired` | `proposed` | **`now >= expires_at_ms`** (a lazy check on read, a start-up sweep and the 24-hour tick of 9.5; the same boundary everywhere: a proposal is live while `expires_at_ms > now`, so at exactly `expires_at_ms` it is expired; tests at `now = expires_at_ms - 1` and `= expires_at_ms`) |
| 8 | `superseded` | `applied` | **another change of the same camera and the same feature reaches `applied`**: in that change's transition into `applied` (`apply`, or the start-up resolution) the `applied` row of that camera and feature becomes `superseded` (`superseded_by` = that change's id; one log row, that change's actor). **There is at most one: a partial unique index (9.5). So the old row becomes `superseded` first, and then the new one `applied`.** **"Earlier" and "later" here mean the order of applying, never the id (#574):** a proposal may be applied after one that was made after it. **The earlier one cannot be reverted on its own (`409 not_applied`), but the owner rule "each change can be reverted" holds:** when the later change is **reverted**, in the **same transaction** as its `reverting -> reverted` (the `failed -> reverting -> reverted` recovery of 9.3a included) the row whose `superseded_by` is that change goes **`superseded -> applied`**, after it (one log row, the reverting actor, `superseded_by` cleared): the only exit of `superseded`. The camera then holds the later change's `before`, which is the earlier `after` **unless the camera was changed outside Wardenlens between the two**. The drift check protects that case: the revert of the earlier change is then `409 drifted` and writes nothing (test: apply A, change the camera outside, apply B, revert B, revert A: a fake camera counts no byte written by the last step). The later change's own revert is the only way back, and only while the earlier row is not pruned (open risk 18) |

`reverted` and `expired` are terminal; `superseded` is closed **except** for its one exit back to `applied` (code 8); `failed` is terminal **except** for the recovery of 9.3a. `apply` and `revert` are idempotent on a retry that finds the target state already
reached (a repeated `apply` of an `applied` change returns it, 200).

**9.3 Apply, step by step.** (1) policy 9.1; (1a) **obtain the driver's session permit** (5.3: for a vendor-account driver, the login budget; wait up to 20 s, else `429
vendor_rate_limited`, retryable, **state unchanged**, so a refusal here is not a failure); (2) CAS `proposed -> applying` **only while `expires_at_ms > now`** (an expired proposal becomes `expired` and is refused,
`409 proposal_expired`) and **only while the camera's generation (9.5) equals the change's** (else `failed(camera_replaced)`, nothing
written) **and only while the host fingerprint (9.5) equals the one taken at propose** (else `failed(identity_changed)`, nothing written);
**one `applying` or `reverting` change per camera**: a partial unique index, else `409 change_in_progress`; (3) **re-read** the camera: if the value is not equal to the stored `before` the change
is `failed(stale)` and **nothing is written** (someone changed the camera since the preview); **(3a) in the same transaction as the step-4 start, set
`wrote = 1`** (the marker "a write may have reached the camera"; before it, no failure can have changed the camera); (4) `write(after)`; (5) read back with up to
3 attempts 2 s apart, extended by `cameras.change_verify_deadline_secs` (default **120 s**) when the connection drops (a camera that
reboots after a write; ADR 0002 risk 9: whether it does is untested): equal to `after` is `applied` (**and, in the same transaction, the `applied` change of that camera and feature becomes `superseded` first, 9.2 code 8**); not equal is `failed(verify_mismatch)`
**and an automatic restore write of `before` is tried once, its outcome recorded**; no answer in time is `failed(verify_timeout)` with **no
restore** (the camera may be rebooting; the state says "needs attention"). Every transition is one journal transaction with the actor.
**Revert** is the mirror image: allowed from `applied` (and from `failed` as in 9.3a), gated by 9.1's revert column (**including rule 1: a revert on a camera that is not lent is `403 changes_disabled`, nothing written**); the same identity checks (generation and host fingerprint, recomputed **before any write**); re-read; if the current value is not `after` it is `failed(drifted)` and
**nothing is written** (a later change made by someone else is not overwritten); otherwise write `before` (from `before_raw` when present,
re-parsed), read back, `reverted` (**and, in the same transaction, the row this change superseded goes back to `applied`, 9.2 code 8**).
**A crash** mid-write leaves `applying` or `reverting`. **An `applying` row with `wrote = 0` becomes `failed(interrupted)` at start-up, without a read and
on every camera (#574):** Wardenlens wrote nothing, so a camera that holds `after` got it from someone else, and an `applied` row with
`wrote = 0` could be neither recovered nor kept by the prune. `serve` resolves each other row at start-up by one read **(rule 1 first: a change whose camera is not lent, nor has `allow_changes`, is
never contacted, see below)** (**refused with `failed(camera_replaced)` or `failed(identity_changed)`
and no read at all when the generation or the host fingerprint differs**): equal to the target is `applied` (**superseding the `applied` row exactly as in step 5**) or
`reverted` (**restoring the row it superseded, 9.2 code 8**); equal to the origin is `failed(interrupted)`; neither is `failed(interrupted)` and a health flag (the same read is the
only action; it **never writes**). **A change whose driver needs a vendor account (Tapo) and whose resolution cannot read the camera because the
mode is not `full` or the grant or account is gone** is not read at all: it becomes **`failed(vendor_unavailable)`** (its `wrote` marker kept), the
camera's health shows `degraded: vendor_account_unavailable`, and it follows 9.3a afterwards (if `wrote = 1` and the mode is `full` again, a
revert may recover it). The 9.3a table lists this case.
**Start-up resolution never contacts a camera that rule 1 does not allow.** The resolution is a camera read through the camera's own
credential or a vendor login, so it is gated by rule 1 (not lent and `allow_changes` off) **before any connection**. This is what keeps a
staging service started from a copy of a production index from logging in to production cameras (and feeding their lock-out counters). Such a row
**stays exactly as it is** (`applying` or `reverting`, nothing written, no read), the camera's health shows `degraded: change_unresolved`, the one-active
slot stays held (a new proposal is `409 change_in_progress` until it is resolved), and the resolution runs again at the next start-up
at which rule 1 allows it. The ends that need no contact (`wrote = 0`, `camera_replaced`, `identity_changed`, `vendor_unavailable`) are not gated. Test: a copy
of an index with an `applying` (`wrote = 1`) and a `reverting` row on cameras that are not lent: a fake camera counts **zero** connections and bytes, the
rows are unchanged, the health flag is set; lend the camera, restart: the row resolves by one read.
**When a journal transaction fails: which error waits for the next start-up (amended by #418).** It rolls back as a whole. What follows
depends on the error and on the step:
- **Transient** (`Unavailable`: no permit or lock within its 2 s; `Busy`: another process holds the writer lock for more than 0.5 s; ADR
  0009 section 7 rule 4). A transaction that **ends** the change (out of `applying` or `reverting`, the resolution at start-up included) is
  **tried again, each try with its own start, after a wait that begins at 100 ms, doubles and is never more than 30 s**, as the event writer
  does. The number of tries has no limit, and they go on when the client has left. The camera is not contacted again for it. A try that finds
  its own transition already in the log is done. Meanwhile health shows `degraded: change_unresolved` and the slot stays held. Reason: the
  camera has the value already, so giving up would turn a wait of 2 s into `409 change_in_progress` until a restart.
- **Transient, before the write to the camera.** A start of an apply or revert (the compare-and-set of step 2, `applied` or `failed` to
  `reverting`) is not tried again: `503`, state unchanged. If step 3a times out, `write(after)` does not run and the change ends
  `failed(interrupted)`, `503`; that end is a transaction of the first kind.
- **Permanent** (every other error: an aborting trigger, a full disk, a constraint), **or the service stops:** no more tries, the row waits
  for the next start-up.

Test (task `cli: wiring`): the index lock is held for 3 s at the last step of an apply: the change ends `applied` without a restart, with one write
to the camera and one log row; the same for a revert; the lock held for 3 s at step 3a: no write to the camera, `failed(interrupted)`, and a new
proposal is accepted.
**When the transaction of a resolution fails for good,** `serve` runs all the
same: the row stays `applying` or `reverting` with its `wrote`, an error is logged, health shows `degraded: change_unresolved`, the slot stays held, and
the next start-up tries again. Nothing is written to the camera, because the journal could not record it. The same holds for a permanent error in the last
transaction of a running apply or revert. Test: a journal that fails once with an aborting trigger: `serve` runs, the row is
unchanged, and the next start resolves it. **Amended by #574.**

**9.3a Recovery from `failed` (a route back to the camera's old value).** A failure can leave `after` on the camera with the journal saying
`failed`. The split is **by phase, not by code**: the change row's `wrote` marker (9.3 step 3a) says whether a write **may have reached the
camera**. **`failed -> reverting` is allowed exactly when `wrote = 1`** (whatever the code: `verify_mismatch`, `verify_timeout`,
`unreachable`, `interrupted`, `vendor_unavailable` met at start-up resolution, and also `credentials_refused` or `write_refused` met **after** the write started, for
example a session that lost its credential between the write and the read-back), by the same `POST .../revert`, gated by 9.1's revert column
(rule 1 included) and the identity checks. **Changes are undone newest first (#574):** while another change of the same camera and feature went
`applying -> applied` after this row's last transition **and is not `reverted`**, the answer is `409 not_applied`, the camera is not contacted and
nothing changes. A newer change that is `failed` counts too: its own revert may have failed before it wrote, so its value can still be on the
camera, and the row it superseded waits for it. Otherwise the old revert would overwrite the newer change, or bring back a row that then
stands beside another `applied` one. The order is that of the log (`pos`, 9.5), not of a clock; a row that came back from `superseded` does not count as
applied later, and neither does an apply that ended `failed`. **The way out when the newer change cannot be reverted** (the camera no longer holds its
`after`): propose a new change with the wanted value, which no old row blocks; or set the camera itself to the newer change's `after` and
revert it, then the older ones. A value that rule 4 refuses can only be set on the camera itself. **A fresh re-read then decides:** equal to `after` means the revert proceeds (write `before`, read
back, `reverted`); **equal to `before` means an earlier revert attempt had already landed (a `reverting -> failed` after a write that
succeeded, for example a read-back timeout), and counts only for a row whose log holds a transition into `reverting`** (for a revert that failed before its
own write, `drifted` included, someone else put the value back: it is what that revert asked for, so the row ends the same way): the change goes `failed -> reverting -> reverted` in one transaction with two log rows and
no write**; anything else is refused (`409 not_applied`, nothing written, state unchanged) and the admin proposes a new change from the camera's
actual value. **A `failed` row with no `reverting` entry in its log** (an apply that failed, whose automatic restore, or a camera that never took the write,
left `before` on the camera) **is `409 not_applied` and never becomes `reverted`**: no revert ran, and a `reverted` row would claim one. **`wrote = 0` is never recoverable** (nothing was written; the same codes met **before** the write, at the permit, the CAS, the
re-read or the login of an **apply**, are "never wrote"). **A revert starts only from a row with `wrote = 1` and nothing clears the marker, so every
failure during a revert has `wrote = 1`**, before its own write too. **`stale` is decided before step 3a, `drifted` only by a revert, and `camera_replaced` and `identity_changed` are never
recoverable whatever `wrote` says**: a start-up resolution can set them on a row with `wrote = 1`, and every revert's identity check refuses
that row (`409 camera_replaced` or `camera_identity_changed`, nothing written). A recovery that fails is again `failed` (a log row each time).
**The 9.3a table** (the state-table test asserts every row):

| `failed` with | `wrote` | revert |
|---|---|---|
| `stale` | 0 | refused (`not_applied`) |
| `camera_replaced`, `identity_changed` | 0 or 1 | refused (identity check) |
| `credentials_refused`, `unreachable`, `write_refused`, `vendor_unavailable` (an apply, any phase before step 3a), `interrupted` (a crash before step 3a, found at start-up, or a time-out of step 3a) | 0 | refused (`not_applied`) |
| `verify_mismatch`, `verify_timeout`, `interrupted`, `credentials_refused`, `unreachable`, `write_refused`, **`vendor_unavailable` (start-up resolution)** | 1 | re-read equals `after`: reverting; equals `before` **and the log holds a `reverting` entry**: reverted without a write; **equals `before` without one, or neither: `not_applied`** |
| `drifted` (only a revert sets it) | 1 | as the row above |
| `credentials_refused`, `unreachable`, `write_refused`, `verify_mismatch`, `verify_timeout`, `interrupted`, `vendor_unavailable`, **during a revert, before or after its own write** | 1 | as the row above; the log holds a `reverting` entry |
| any | 1 | while another change of the camera and feature, applied after this row's last transition, is not `reverted`: `not_applied`, no contact |
| any | 1 | on a camera that is not lent: `changes_disabled`; through a vendor-account driver outside `full`: `mode_forbids` or `grant_missing` (state unchanged) |

**State-table test obligation:** the table test of 9.2 enumerates every (state, `wrote`,
failure code, action) combination, each with and without a change applied later, and asserts exactly the transitions above, including that `failed(stale, wrote=0)` cannot be reverted,
that `failed(drifted, wrote=0)` does not exist (`reverting -> failed(drifted)` keeps `wrote = 1`), `failed(interrupted, wrote=0)` and `failed(credentials_refused, wrote=0)` cannot, `failed(credentials_refused, wrote=1)` can when the re-read equals `after`, `failed(verify_timeout,
wrote=1)` can, **`failed(identity_changed, wrote=1)` cannot, and `failed(vendor_unavailable, wrote=1)` from a start-up resolution can once the mode is `full`**;
an integration test runs apply, camera reboots past the deadline, `failed(verify_timeout)`, revert after the camera returns; and one runs a
revert whose write landed but whose read-back timed out (`failed`), then a second revert that finds `before` and ends `reverted` with no write; **and `failed(verify_mismatch, wrote=1)` after the automatic restore (a fake camera holding `before`, no `reverting` entry in the log) is `not_applied` with no write.**

**9.4 Failure codes** (stable, `failure` column): 1 `stale`, 2 `write_refused`, 3 `verify_mismatch`, 4 `verify_timeout`, 5 `unreachable`,
6 `credentials_refused`, 7 `interrupted`, 8 `drifted`, 9 `camera_replaced` (the camera id now names another device or host: 9.5),
10 `vendor_unavailable` (the mode or the grant stopped a vendor-account driver mid-change), 11 `identity_changed` (the camera's host fingerprint
differs from the one taken at propose, 9.5). `vendor_unavailable` is also set by the start-up resolution of 9.3. `vendor_rate_limited` is **not** a failure code: it is a refusal before the CAS (9.3 step 1a). A change never carries a credential, host or raw camera payload in a failure.

**9.5 Journal (index; append-only history, mutable current row).**

```sql
CREATE TABLE camera_changes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  camera_id TEXT NOT NULL CHECK (length(camera_id) BETWEEN 1 AND 32),          -- no FK: removing a camera keeps its journal
  camera_gen INTEGER NOT NULL CHECK (camera_gen >= 1),                         -- the camera's generation when proposed (below)
  host_fp BLOB NOT NULL CHECK (length(host_fp) = 32),                          -- keyed hash of the configured host string and port at propose (below)
  wrote INTEGER NOT NULL DEFAULT 0 CHECK (wrote IN (0, 1) AND (wrote = 1 OR state IN (1, 2, 6, 7))),  -- 1 once a write may have reached the camera (9.3 step 3a)
  feature INTEGER NOT NULL CHECK (feature BETWEEN 1 AND 255),                  -- ConfigFeature::code
  driver INTEGER NOT NULL CHECK (driver BETWEEN 1 AND 255),                    -- DriverKind::code; the range is checked in core (from_code), so a new driver needs no table rebuild
  state INTEGER NOT NULL CHECK (state BETWEEN 1 AND 8),                        -- 9.2 codes (8 superseded); a new state would need a migration
  superseded_by INTEGER CHECK ((state = 8) = (superseded_by IS NOT NULL)),     -- the id of the change that superseded this one (9.2 code 8); no FK: the prune may delete either row
  before_json TEXT NOT NULL CHECK (length(before_json) <= 4096), after_json TEXT NOT NULL CHECK (length(after_json) <= 4096),
  before_raw BLOB CHECK (before_raw IS NULL OR length(before_raw) <= 8192),
  actor_kind INTEGER NOT NULL CHECK (actor_kind IN (1, 2)), actor_ref TEXT NOT NULL CHECK (length(actor_ref) BETWEEN 1 AND 64),  -- 1 user name, 2 token id
  created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL, applied_at_ms INTEGER, reverted_at_ms INTEGER,
  failure INTEGER CHECK (failure IS NULL OR failure BETWEEN 1 AND 255)) STRICT;
CREATE INDEX camera_changes_camera ON camera_changes (camera_id, id DESC);
CREATE UNIQUE INDEX camera_changes_one_active ON camera_changes (camera_id) WHERE state IN (2, 4);
CREATE UNIQUE INDEX camera_changes_one_applied ON camera_changes (camera_id, feature) WHERE state = 3;  -- 9.2 code 8
CREATE TABLE camera_generations (camera_id TEXT PRIMARY KEY, gen INTEGER NOT NULL CHECK (gen >= 1)) STRICT;   -- survives the camera's deletion
INSERT INTO camera_generations (camera_id, gen) SELECT id, 1 FROM cameras;      -- the cameras that predate this migration
CREATE TABLE camera_change_log (                                                -- append-only except the prune's delete below
  pos INTEGER PRIMARY KEY,                                                      -- the order of all transitions, without a clock: a new row gets the highest + 1
  change_id INTEGER NOT NULL REFERENCES camera_changes (id), seq INTEGER NOT NULL, at_ms INTEGER NOT NULL,
  from_state INTEGER NOT NULL, to_state INTEGER NOT NULL, actor_kind INTEGER NOT NULL, actor_ref TEXT NOT NULL, failure INTEGER,
  UNIQUE (change_id, seq)) STRICT;
CREATE TABLE camera_change_prune_gate (id INTEGER PRIMARY KEY CHECK (id = 1), open INTEGER NOT NULL CHECK (open IN (0, 1))) STRICT;
INSERT INTO camera_change_prune_gate VALUES (1, 0);                             -- the prune opens it inside its own transaction and closes it before commit
-- "Closed" below means: state 5, 6, 7 or 8, or state 3 (applied) with an ORPHANED camera: the camera id is gone from `cameras`, or its generation moved on
-- (camera_generations.gen <> camera_gen), so a revert can never be accepted again (`camera_replaced`). Triggers T2 and T3 spell it out; none reads a clock.
-- T0: the gate row is never deleted
CREATE TRIGGER camera_change_prune_gate_fixed BEFORE DELETE ON camera_change_prune_gate BEGIN SELECT RAISE(ABORT, 'gate'); END;
-- T1: the log changes only by append
CREATE TRIGGER camera_change_log_no_update BEFORE UPDATE ON camera_change_log BEGIN SELECT RAISE(ABORT, 'append-only'); END;
-- T2: a log row goes only inside the prune (gate open) and only with a closed parent; so a closed change's log rows are undeletable on their own
CREATE TRIGGER camera_change_log_delete BEFORE DELETE ON camera_change_log
  WHEN NOT (EXISTS (SELECT 1 FROM camera_change_prune_gate WHERE open = 1)
            AND EXISTS (SELECT 1 FROM camera_changes c WHERE c.id = OLD.change_id
                        AND (c.state IN (5, 6, 7, 8)
                             OR (c.state = 3 AND (NOT EXISTS (SELECT 1 FROM cameras k WHERE k.id = c.camera_id)
                                                  OR c.camera_gen <> COALESCE((SELECT g.gen FROM camera_generations g WHERE g.camera_id = c.camera_id), c.camera_gen))))))
  BEGIN SELECT RAISE(ABORT, 'retention'); END;
-- T3: a change goes only inside the prune and only when closed (the foreign key then forces the log to go first)
CREATE TRIGGER camera_changes_delete BEFORE DELETE ON camera_changes
  WHEN NOT (EXISTS (SELECT 1 FROM camera_change_prune_gate WHERE open = 1)
            AND (OLD.state IN (5, 6, 7, 8)
                 OR (OLD.state = 3 AND (NOT EXISTS (SELECT 1 FROM cameras k WHERE k.id = OLD.camera_id)
                                        OR OLD.camera_gen <> COALESCE((SELECT g.gen FROM camera_generations g WHERE g.camera_id = OLD.camera_id), OLD.camera_gen)))))
  BEGIN SELECT RAISE(ABORT, 'retention'); END;
-- T4: a reverted or expired row is never updated; a superseded row is updated only by the one exit of 9.2 code 8: back to applied, wrote unchanged,
-- and only when the change named in superseded_by (same camera, same feature) is already `reverted` (the service does both in one transaction)
CREATE TRIGGER camera_changes_closed BEFORE UPDATE ON camera_changes
  WHEN OLD.state IN (5, 7)
    OR (OLD.state = 8 AND NOT (NEW.state = 3 AND NEW.wrote = OLD.wrote
                               AND EXISTS (SELECT 1 FROM camera_changes s WHERE s.id = OLD.superseded_by AND s.state = 5
                                           AND s.camera_id = OLD.camera_id AND s.feature = OLD.feature)))
  BEGIN SELECT RAISE(ABORT, 'terminal'); END;
-- T4b: a row becomes superseded only from applied, by a change of the same camera and feature that is `applying` and has written, whatever its id
-- (the next statement of the same transaction makes that one applied; the other order would break camera_changes_one_applied)
CREATE TRIGGER camera_changes_supersede BEFORE UPDATE ON camera_changes
  WHEN NEW.state = 8 AND OLD.state <> 8
   AND NOT (OLD.state = 3 AND EXISTS (SELECT 1 FROM camera_changes s WHERE s.id = NEW.superseded_by AND s.state = 2 AND s.wrote = 1
                                      AND s.camera_id = OLD.camera_id AND s.feature = OLD.feature))
  BEGIN SELECT RAISE(ABORT, 'supersede'); END;
-- T5: a failed row leaves `failed` only into reverting, only with wrote = 1 (kept at 1); so failed -> failed, and any other update of a failed row, is refused.
-- And not until every change applied after this row's last transition is `reverted` (9.3a). The row is updated first, its log row follows
CREATE TRIGGER camera_changes_failed_exit BEFORE UPDATE ON camera_changes
  WHEN OLD.state = 6 AND NOT (NEW.state = 4 AND OLD.wrote = 1 AND NEW.wrote = 1
    AND NOT EXISTS (SELECT 1 FROM camera_changes s JOIN camera_change_log l ON l.change_id = s.id
                    WHERE s.state <> 5 AND s.camera_id = OLD.camera_id AND s.feature = OLD.feature AND l.from_state = 2 AND l.to_state = 3
                      AND l.pos > (SELECT COALESCE(MAX(o.pos), 0) FROM camera_change_log o WHERE o.change_id = OLD.id)))
  BEGIN SELECT RAISE(ABORT, 'failed-exit'); END;
-- T6: updated_at_ms never goes back, and wrote never goes 1 -> 0 (a row cannot leave the cap's count). The writer stores max(OLD.updated_at_ms, now), so a clock step back cannot trip it
CREATE TRIGGER camera_changes_monotonic BEFORE UPDATE ON camera_changes
  WHEN NEW.updated_at_ms < OLD.updated_at_ms OR NEW.wrote < OLD.wrote
  BEGIN SELECT RAISE(ABORT, 'monotonic'); END;
-- T7: wrote goes 0 -> 1 only while the row is `applying` (9.3 step 3a)
CREATE TRIGGER camera_changes_wrote_phase BEFORE UPDATE ON camera_changes
  WHEN NEW.wrote = 1 AND OLD.wrote = 0 AND OLD.state <> 2
  BEGIN SELECT RAISE(ABORT, 'wrote-phase'); END;
-- T8: once a write may have reached the camera (wrote = 1, also in the very update that sets it) the whole change is frozen: what, where and the revert target
CREATE TRIGGER camera_changes_frozen BEFORE UPDATE ON camera_changes
  WHEN (OLD.wrote = 1 OR NEW.wrote = 1)
   AND (NEW.before_json IS NOT OLD.before_json OR NEW.before_raw IS NOT OLD.before_raw
        OR NEW.camera_gen IS NOT OLD.camera_gen OR NEW.host_fp IS NOT OLD.host_fp
        OR NEW.camera_id IS NOT OLD.camera_id OR NEW.feature IS NOT OLD.feature
        OR NEW.driver IS NOT OLD.driver OR NEW.after_json IS NOT OLD.after_json)
  BEGIN SELECT RAISE(ABORT, 'frozen'); END;
-- T9: a change starts as a new proposal; every other state is reached by an update, so T4 to T8 see it
CREATE TRIGGER camera_changes_insert BEFORE INSERT ON camera_changes
  WHEN NOT (NEW.state = 1 AND NEW.wrote = 0 AND NEW.superseded_by IS NULL AND NEW.failure IS NULL)
    OR EXISTS (SELECT 1 FROM camera_changes c WHERE c.id = NEW.id)
  BEGIN SELECT RAISE(ABORT, 'insert'); END;
-- T10 to T12 (and the EXISTS of T9): no insert takes the key of an existing row, so INSERT OR REPLACE replaces nothing
CREATE TRIGGER camera_change_log_insert BEFORE INSERT ON camera_change_log
  WHEN EXISTS (SELECT 1 FROM camera_change_log l WHERE l.pos = NEW.pos OR (l.change_id = NEW.change_id AND l.seq = NEW.seq))
  BEGIN SELECT RAISE(ABORT, 'append-only'); END;
CREATE TRIGGER camera_change_prune_gate_insert BEFORE INSERT ON camera_change_prune_gate BEGIN SELECT RAISE(ABORT, 'gate'); END;
CREATE TRIGGER camera_generations_insert BEFORE INSERT ON camera_generations
  WHEN EXISTS (SELECT 1 FROM camera_generations g WHERE g.camera_id = NEW.camera_id)
  BEGIN SELECT RAISE(ABORT, 'generation'); END;
```

**Why triggers against `INSERT OR REPLACE` (#574).** It deletes the row in its way without running that table's delete triggers, unless the connection
has `recursive_triggers = ON`, which is off by default and which the index does not set. A trigger is part of the file and holds for every
connection. The bump of a generation is therefore an `UPDATE`, and an `INSERT` only when no row was there: an upsert would trip T12.
`UPDATE OR REPLACE` cannot remove another change either: its log rows hold it by the foreign key, which the index does set.

**Each obligation, the trigger that enforces it, and its test** (SQL probes through the index crate, each run **before** the prune tests and
each one of them the kill for a mutant that drops that trigger or its `WHEN` clause; the DDL above was run on SQLite 3.46.1 and every probe
below behaved as stated; those of #574, and all the others again with them, on 3.46.1. **Which message:** when two triggers apply to one statement SQLite reports **one** abort, observed to be the
**later-created** trigger's (T8 before T7 before T6 before T5 before T4b before T4); so a probe that breaks two rules is asserted to abort **with
that trigger's message**, as listed, and a single-fault probe with its own):

| obligation | trigger | test (the statement must abort with the named message; "ok" must succeed) |
|---|---|---|
| a closed change's log rows are undeletable **on their own** | T2 | `DELETE FROM camera_change_log WHERE change_id = <a reverted/failed/expired/superseded change>` outside the prune: `retention`; the same inside the prune (gate open) is ok |
| an `applied` change of an **orphaned** camera (id gone from `cameras`, or `camera_generations.gen` moved past `camera_gen`) is closed, a live one is not | T2, T3 | inside the prune: its log row and its row delete ok after the camera was deleted, and after the generation was bumped; with the camera present and the generation equal: `retention`; a `reverting` row of a deleted camera: `retention` (start-up resolution closes it first, 9.3) |
| a live change's log and the change itself cannot be deleted, even inside the prune | T2, T3 | delete of a log row or of the row of a state 1 to 4 change with the gate open: `retention` |
| a change cannot be deleted before its log | T3 + foreign key | prune order swapped (parent first): `FOREIGN KEY constraint failed` |
| a change cannot be deleted outside the prune | T3 | `DELETE FROM camera_changes` of a terminal change with the gate closed: `retention` |
| the log changes only by append | T1 | `UPDATE camera_change_log ...`: `append-only` |
| a reverted or expired row stays as it was | T4 | `UPDATE camera_changes SET updated_at_ms = ...` on each: `terminal` |
| a superseded row leaves only to `applied`, only after its superseder is `reverted` | T4 | on a `superseded` row: any update while the superseder is not `reverted`: `terminal`; to `reverting` after the superseder is `reverted`: `terminal`; to `applied` with `superseded_by` NULL after it is `reverted`: ok; the same with `wrote` 1 to 0: `monotonic` (T6 reports first) |
| a row becomes superseded only from `applied`, by an `applying` change of the same camera and feature that has written | T4b | `applied -> superseded` with `superseded_by` = its own id, a `proposed` change, an `applying` one with `wrote = 0`, or another camera's or feature's `applying` change: `supersede`; `failed -> superseded`: `failed-exit`; with an `applying` change with `wrote = 1` of the same camera and feature, of a higher or a lower id: ok |
| one `applied` row per camera and feature | index `camera_changes_one_applied` | a second change set to `applied` before the first is `superseded`: `UNIQUE constraint failed`; in the order of 9.2 code 8: ok; two features of a camera: ok |
| the order of applying counts, not the id (#574) | T4b, T4 | propose P1 (X to Y) and P2 (X to Z), apply P2, propose and apply P3 (Z to X), apply P1: ok, P1 is the only `applied` row; revert P1: P3 is `applied`; revert P3: P2 is `applied` |
| a newer change is not overwritten by the recovery of an older one | T5 | apply A (X to Y), camera set to W outside, revert A: `failed(drifted)`, apply B (W to Y), revert A: `failed-exit`, B stays `applied`; revert B, then `failed -> reverting` of A: ok (the service's re-read decides) |
| a recovery does not bring back a row beside a newer one | T5, index | apply A0 (X to Y) and A (Y to Z), revert A fails `unreachable`, apply B (Z to W) and C (W to Z), revert A: `failed-exit`, C is the only `applied` row; revert C, B, A: each ok, then A0 is `applied` |
| the same after a drifted revert | T5, index | apply B (X to Y) and C (Y to Z), camera set to W outside, revert C: `failed(drifted)`, apply D (W to Z), revert C: `failed-exit`, D is the only `applied` row |
| a newer change whose own revert failed still counts | T5 | apply A (X to Y), camera set to W outside, revert A: `failed(drifted)`, apply B (W to Y), revert B fails `unreachable`, revert A: `failed-exit`; revert B, then A `failed -> reverting`: ok |
| two failed reverts do not block the camera | T5, index | apply A0 (X to Y) and A (Y to Z), revert A fails `unreachable`, apply B (Z to Y) and C (Y to Z), revert C fails `unreachable`; revert A: `failed-exit`, also when the camera is set to Z outside; then C, B, A and A0 are each reverted: ok |
| a failed recovery does not make a row the newest | T5 | the same, but A is tried first, so that it would fail a second time: `failed-exit`; revert C, camera set to Z outside, revert A: `failed-exit`, B is the only `applied` row |
| no order of steps breaks 9.2 to 9.3a | all | a random search, seeds fixed: applies (an older proposal first, too), reverts, failures before and after each write, crashes with a start-up, and outside changes, on two and three values. After each order: no statement aborted, no row is left `applying` or `reverting`, no revert wrote over a newer change that was applied and is not `reverted`; newest first, each with the camera put to its `after`, all applied changes end `reverted`; and a new change can be applied |
| a row restored from `superseded` does not count as applied later | T5 | apply P (X to Y); apply A (Y to Z) ends `failed(verify_timeout)`; apply B (Z to W), revert B (P is `applied` again), revert A: ok |
| `applied`, `reverting`, `reverted` and `superseded` have `wrote = 1` | `CHECK` | `applying` with `wrote = 0` to `applied`: `CHECK constraint failed`; to `failed`: ok. State-table test: a crash after the CAS and before step 3a, the camera then set to `after` outside: start-up gives `failed(interrupted)` and a fake camera counts no connection |
| `superseded_by` is set exactly in state 8 | `CHECK` | `superseded_by` set on a `proposed` row, and the exit of a superseded row to `applied` without clearing it: `CHECK constraint failed` |
| `failed` is left only into `reverting`, only when `wrote = 1` | T5 | `failed -> failed` with `updated_at_ms` moved, or with `failure` changed: `failed-exit`; with `wrote` 1 to 0: `monotonic` (T6 reports first; the row is refused either way); `failed(wrote=0) -> reverting`: `failed-exit`; `failed(wrote=1) -> applied`: `failed-exit`; `failed(wrote=1) -> reverting`: ok |
| `updated_at_ms` is monotonic (T6) **and the writer cannot trip it** | T6 | an update that lowers it, on a row of every state 1 to 4 and 6: `monotonic`; an update that keeps it equal: ok; **writer test (injected clock): a transition after the clock stepped back succeeds and stores `max(OLD.updated_at_ms, now)`, i.e. the old value, and a start-up resolution after a backward step is not aborted** |
| `wrote` goes only 0 to 1 | T6, T7 | `wrote` 1 to 0 on a live row (`applied`, `applying`, `reverting`) and on a `failed` one: `monotonic`; 0 to 1 on a `proposed` row: `wrote-phase`; 0 to 1 on an `applying` row: ok |
| the whole change is frozen once `wrote = 1` | T8 | with `wrote = 1` (an `applied` row, and a `failed(wrote=1) -> reverting` update): an update of `before_json`, `before_raw`, `camera_gen`, `host_fp`, `camera_id`, `feature`, `driver` or `after_json`, one probe each: `frozen`; the update that sets `wrote` 0 to 1 together with any of the eight: `frozen`; the same eight on a `proposed` (`wrote = 0`) row: ok |
| no insert replaces a row | T9 to T12 | with `foreign_keys` on, and `recursive_triggers` off and on, `INSERT OR REPLACE` of the key of: an `applied` change: `insert`; a log row, by `pos` and by `(change_id, seq)`: `append-only`; the gate row: `gate`; a generation: `generation`. `UPDATE OR REPLACE` that sets a second change of a camera to `applying`: `FOREIGN KEY constraint failed` (with the pragma on: `retention`) |
| a change starts as a plain proposal | T9 | an insert with `state` 3, with `wrote` 1, with `superseded_by` set, with `failure` set, one probe each: `insert`; a proposal: ok. So a test reaches every other state by updates, as the service does |
| pruning a superseded row does not block the revert of its superseder | T3, T4 | apply B, apply C, prune B, revert C: ok, no row is restored and nothing aborts (open risk 18) |
| the gate row stays | T0 | `DELETE FROM camera_change_prune_gate`: `gate`; after a prune, and after a prune that failed and rolled back, `open = 0` |

These triggers **guard against service bugs, not against a writer with access to the database file**, who can open the gate, update then
delete, or drop a trigger; they claim nothing about the clock or the age. **What a trigger cannot see is stated, not hidden:** that the
`applied -> superseded` and the `superseded -> applied` updates happen in **the same transaction** as the other change's transition is the
service's rule (the triggers check only the other row's state; the index alone excludes an `applied` pair); a **transaction test** makes the second
statement fail and shows that the first is rolled back (no row is left `reverted` with its predecessor still `superseded`, or `superseded` by a
change that is not `applied`).

**Camera identity (a re-used or re-pointed camera id must never receive another device's write or revert).** Two guards, because the
camera's host lives in the **vault** (`cam:<id>:host`, ADR 0006), changed by `vault set`, `vault rm` and `import-legacy`, none of which can
touch the index:
1. **Host fingerprint (the guard that cannot be bypassed from the vault side).** At propose, `cli` takes the **`CameraEndpoint` it passes to
   the driver** (the configured host string from `cam:<id>:host`, **not a DNS result**, and the port) and
   stores `host_fp = HMAC-SHA256(key, "wl-camera-host-v1" || 0x00 || host || 0x00 || port_be16)` (an `aws_lc_rs::hmac` call; `cli`
   therefore gains the `aws-lc-rs` edge, Owner action 1); every later recomputation uses the endpoint the driver is given for that operation,
   so the fingerprint is of what would be connected to. **`key` is the `secret` vault entry `service:camera-fp-key`: 32 random bytes
   (`aws_lc_rs::rand::fill`, the edge Owner action 1 already lists; not `getrandom`) stored as 64 lowercase hex characters. **Creation rule:
   `serve` creates the entry only when the vault reports it absent (not found), once, under the per-service lock of 7.3; it never overwrites
   an entry and the CLI never creates it.** **A vault that cannot be read (any error but not-found), or a value that is not exactly 64
   lowercase hex characters, is the typed error `FingerprintKeyUnavailable`: fail closed (no fingerprint, no driver start, no apply or revert),
   and the entry is left untouched, never "repaired" by a new key** (an overwrite would silently change every fingerprint and unlock refused
   credentials). Tests, **one each:** (i) absent, and no fingerprint in the index: created exactly once, 64 lowercase hex, two concurrent first needs leave one key and equal
   fingerprints, no health flag; (ii) unreadable vault (a fake vault returning an I/O error): `FingerprintKeyUnavailable`, no write call reaches the vault;
   (iii) malformed value (63 characters, uppercase, a non-hex character): `FingerprintKeyUnavailable` and the vault's bytes for the entry are unchanged
   (compared before and after), so the index holds no plaintext host and no value that can be brute-forced from the small IPv4 space. The same key, with another domain label, keys the camera-credential fingerprint of 5.4. **Apply
   (step 2), revert, the 9.3a recovery and the start-up resolution recompute it and refuse before any write (and, at start-up, before any read)
   when it differs**: `camera_identity_changed` (409) for apply and revert, `failed(identity_changed)` for a change in flight. **Test
   obligation:** apply a change, re-point the host with `vault set cam:<id>:host`, then revert: refused, nothing written (a fake camera counts
   bytes); the same for the port; and an unreadable or malformed `service:camera-fp-key` is the typed error `FingerprintKeyUnavailable`, never a silent pass (an absent one is created once, above).
   **Absent while the index holds fingerprints** (any `camera_changes` or `camera_driver_refusals` row): the vault was lost or replaced. `serve`
   still creates the key, because without one no camera with a vendor driver would report events again, but **not silently**: it logs an
   error and health shows `degraded: fingerprint_key_replaced` until the next start, and for as long as a refusal of another key is held (5.4).
   When the index cannot be asked, no key is created (`FingerprintKeyUnavailable`). The old changes then fail closed as `identity_changed`. Test: a
   journal with one change and an empty vault: the flag is set, one key exists, and a revert is `409 camera_identity_changed` with no byte sent.
   **Amended by #574.**
2. **Generation (delete and re-add).** `camera_generations.gen` is incremented on **every create of a camera id** (an id deleted and added
   again gets the next number, because the table is not tied to `cameras` by a foreign key) and on a change of the camera's **model or RTSP port
   in the index**. The migration gives every camera that exists generation 1, and a create stores the stored number plus 1, or 1 for an id
   that has none (`UPDATE` first, T12); without the backfill a camera that predates the migration would come back with the generation its old changes carry.
   Test (#574): migrate an index that holds a camera, apply a change, delete the camera and add it again: a revert is `camera_replaced`.
   A change records the generation at propose; apply, revert, recovery and start-up resolution refuse on a mismatch
   (`camera_replaced`). A test per registry writer entry point (`camera add`, `camera set`, `import`) shows the bump.
Residual: a DHCP re-assignment to another device **with an unchanged configured host** is not detected by either guard; the stale check of
9.3 step 3 (the camera must still hold `before`) and the drift check of a revert are the remaining defences (open risk 13).

**Retention and the cap.** `updated_at_ms` is the time of the last transition, **stored as `max(OLD.updated_at_ms, now)`** (the first
transition stores `now`): a wall clock stepped back can therefore never trip T6 or wedge a row (an `applying` row would otherwise hold the
camera's one-active slot and make the start-up resolution abort), and a clock stepped far forward and corrected later leaves those rows with a
future `updated_at_ms`: they are **kept longer, never pruned early**, and still transition. Expiry (9.2 code 7) and the prune's ages use `now`.
**The selection is the prune's, not a trigger's:** `prune(now: UnixMs, scope)` (the same shape as every index statement: `now` is a bound
parameter, never read inside SQL) runs **in one transaction**: set the gate of 9.5 open, delete the `camera_change_log` rows first and then the
`camera_changes` row, set the gate closed, commit (a failure rolls everything back, the gate included). It deletes **closed** changes (T2/T3 of
9.5: states 5 `reverted`, 6 `failed`, 7 `expired`, 8 `superseded`, **and 3 `applied` when its camera is orphaned**) with `updated_at_ms < now - 365 days`
**if `wrote = 1`**, or `updated_at_ms < now - 7 days` **if `wrote = 0`** (a proposal that expired or failed before any write: it never touched a
camera and keeps no evidence worth a year).

- **Orphaned camera (explicit rule, no new state).** A change whose camera id is **gone from `cameras`, or whose generation moved on**
  (`camera_generations.gen <> camera_gen`: the id was deleted and re-added, or its model or RTSP port changed) can **never** be reverted again
  (`camera_replaced`, 9.5). Its `applied` row would otherwise never be terminal and its `failed` row would stay protected for ever. The
  prune therefore treats an orphaned `applied` row as closed (the triggers T2 and T3 say the same) and **lifts the latest-failed exemption below
  for an orphaned camera**; both then follow the ordinary 365-day (or `--older-than`) age rule. A `reverting` or `applying` row is not closed:
  the start-up resolution (9.3) turns it into `failed(camera_replaced)` first. Tests: delete a camera, then its `applied` and its latest
  `failed(wrote=1)` rows are pruned by the age rule and not before; bump the generation of a present camera: the same; a present camera at its
  generation: its `applied` row is kept at any age.
- **A `failed` row with `wrote = 1` that is still the latest `wrote = 1` row of its (camera, feature), the one whose entry into `applying` has the
  highest `pos` (a lower id may be applied last, 9.2 code 8), and whose camera is not orphaned is kept
  by every prune** (it may be the only route back, 9.3a); the command's output reports how many were kept, and deleting them takes the
  explicit flag `--include-latest-failed`.
- **The automatic prune (`serve`).** `serve` runs, at **start-up and every 24 hours** (injected clock), first the expiry sweep (every
  `proposed` row with `now >= expires_at_ms` becomes `expired`, one log row each: a proposal nobody reads again must not stay `proposed`
  for ever) and then `prune(now, Automatic)`, which deletes **only closed rows with `wrote = 0`** and older than 7 days (`<`). It never
  touches a `wrote = 1` row: those go only by the owner's command below. **Bound of the `wrote = 0` rows:** the propose rate is 120 an hour
  (9.6), and a row lives at most 9 days and 1 hour: a never-read proposal that is still live at a tick (made up to 1 hour before it, the longest
  TTL) is expired by the next tick, is exactly 7 days old at the tick 7 days later and is kept there (`<`), and goes one tick after that. So
  at most 120 x (24 x 9 + 1) = **26,040** rows exist at any time, plus at most one unresolved row per camera (9.3).
  **Multi-tick test (fake clock):** seed rows at ages around 7 days; tick at start-up (nothing younger than
  7 d goes), advance 24 h per tick for 9 ticks, assert that each row goes at the first tick at which it is older than 7 d (and not before:
  `now - updated_at_ms` = 7 d - 1 ms, exactly 7 d and + 1 ms), that a never-read proposal made 1 ms after the
  start-up tick, and one made just before it, are expired at tick 1, still there at tick 8 and gone at tick 9, that no `wrote = 1` row and no
  non-closed row is ever deleted, and that a tick that fails halfway leaves the gate closed and every row in place.
- Test obligations (in the prune's tests): at **`now - updated_at_ms` = 365 d - 1 ms** a `wrote = 1` row is kept, at **exactly 365 d** it is kept
  (`<`, not `<=`), at **+ 1 ms** it is pruned with its log; the same three for 7 d with `wrote = 0`; a non-closed row of any age is kept; a latest
  `failed(wrote=1)` row of a present camera of any age is kept, and a `failed` row that a newer `wrote = 1` change of the same camera and
  feature follows is pruned on schedule; the log is deleted before the parent (a mutation that swaps the order fails on the foreign key); a prune
  that fails halfway leaves the gate closed and every row in place.

**The cap counts rows that touched a camera:** at most **10,000** `camera_changes` rows with `wrote = 1` (any state); `wrote = 0` rows are not
counted (the automatic prune above bounds them). **The cap's remedy works because every `wrote = 1` row ends closed:** `reverted`, `failed`
(only the latest of its camera and feature, on a camera that is not orphaned, is protected, so at most cameras x features rows are exempt),
`expired` (only with `wrote = 0`), `superseded` (9.2 code 8; closed at once, also while its superseder is live: if it had to wait, a chain under one
`applied` row would never close and the cap would have no remedy; the price is open risk 18) or
`applied` of an orphaned camera; and the one `applied` row per (camera, feature) that is current is bounded by cameras x features. At the cap a
new **proposal** is refused (`journal_full`, 507) naming the remedy: the owner runs `wardenlens camera-changes prune --older-than <days>`, which
prunes closed `wrote = 1` rows through the same prune statement and the same exemption, **never touching a non-closed row**. **The floor of
`<days>` depends on the row:** **1 day for `superseded` and `reverted` rows** (they are the bulk: every apply that is later replaced or undone),
**30 days for every other row** (a non-latest `failed` row, an orphaned `applied` row: evidence of something that went wrong). A value below 1 is a
usage error; a value from 1 to 29 prunes only `superseded` and `reverted` rows and the command's output reports how many of the other class were
kept and why. **Arithmetic for the 83-hour fill (9.6):** at the maximum rate (120 proposals an hour, every one applied and then superseded) the
cap is full after 10,000 / 120 = 83 hours (about 3.5 days). At most 120 x 24 = **2,880** rows are younger than 1 day, so `--older-than 1`
frees at least 10,000 - 2,880 - (cameras x features, the current and the exempt rows) rows, which is more than 7,000 for any site this ADR
meets, so a proposal is accepted again at once; the 30-day floor alone would have kept the journal full for 27 days. **Residual (open
risk 19):** the 30-day class is not freed sooner, so an admin who produced 10,000 `failed` rows with real write attempts keeps proposals refused for
up to 30 days. Test: fill the journal to the cap with applied-then-superseded rows aged 25 h to 83 h, see `507`, run `--older-than 1`, see a
proposal accepted and every row younger than 1 day, every current `applied` row and every latest `failed` row still present; `--older-than 0`
is refused; `--older-than 7` leaves a 10-day-old non-latest `failed` row and `--older-than 30` removes it. `before_json`/`after_json` are the typed
values of 2 (no secrets by construction); `before_raw` is the camera's own bytes, driver-private and bounded, used only for exact restore. The
leak scan (ADR 0006 section 7) is run over a journal export in the tests.

**9.6 Rates and the arithmetic (so the journal cannot be filled by a script).** Propose is limited to **12 per camera per hour** and
**120 per hour in total** (`429 too_many_proposals`, `Retry-After`). **Both are counted from the journal, in the transaction that inserts the
proposal, so a restart does not reset them (#574):** refused when the newest 12 rows of the camera, or the newest 120 of all, by id, were all created in
`(now - 1 h, now]`. No such row can be pruned yet (the shortest age is 1 day). A clock that steps back frees one more hour's budget; it never blocks
proposals. Test: 12 proposals (at most 7 of them live, rule 6), restart, the 13th is `429`, and 1 h after the first it is accepted. Apply and revert
are gated by the proposals they follow and by the login budget of 5.3. Arithmetic: `wrote = 0` rows are at most 120 x (24 x 9 + 1) = **26,040** at any time (9.5: the automatic prune runs
on a 24-hour tick and deletes them when they are more than 7 days past their last transition); a `wrote = 1` row needs an apply, so at the total maximum of 120 per hour the
10,000 cap is reached in 10,000 / 120 = **83 hours**. **The cap is therefore reachable in under 365 d at the maximum rate**, and this ADR does
not pretend otherwise: it bounds disk (a row is at most 4 + 4 + 8 KiB of values plus its log: about **165 MiB** for 10,000 `wrote = 1` rows,
plus the live `wrote = 0` rows, 26,040 x 16 KiB = **407 MiB** and about 8 MiB of their log, so **about 580 MiB combined at the maxima**; the
implementing task measures the real row size and records it), the cap's refusal names a remedy whose floor is 1 day for the bulk of the rows
(9.5), and a human making changes (tens a day at most) reaches it in about **a year or more**. The automatic prune touches only `wrote = 0` rows
(they never touched a camera); a `wrote = 1` row goes only by the owner's command (`--older-than` defaults to 365).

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
| `POST /api/v1/cameras/{id}/tls-pin/preview`, `PUT /api/v1/cameras/{id}/tls-pin` | section 6.3 | `{"sha256":"<64 hex>"}`; after a mismatch `{"sha256":"..","replace":true,"old_sha256":".."}` (6.3). Errors: `409 pin_exists`, `409 pin_old_mismatch`, `409 capture_changed` (the second capture differs from the posted value), `422` for a malformed fingerprint; `503 driver_unavailable` when the camera cannot be reached |
| `POST /api/v1/cameras/{id}/driver-retry` | clear the camera's credential-refusal rows so one more authentication is allowed (5.4) | empty body; `200 {"cleared":n}`; `404 not_found`; `429 retry_too_soon` (one per camera per 60 s) |
| `GET /api/v1/cameras/{id}/changes` | list (`limit` 1..=100, default 20, `cursor`) | |
| `POST /api/v1/cameras/{id}/changes` | propose: `{"feature":"service_ports","intent":{"set_service_enabled":{"service":"http","enabled":true}}}` | 1 KiB; **`201` with the change**; errors: `403 forbidden`, `403 changes_disabled`; `404 not_found`; `409 camera_identity_changed`, `409 camera_replaced`, `409 mode_forbids`, `409 grant_missing`; `422 feature_not_configurable`, `422 would_break_ingest`, `422 no_change`; `429 too_many_proposals`; `503 driver_unavailable`; `507 journal_full` |
| `GET /api/v1/cameras/{id}/changes/{change}` | one change | |
| `POST /api/v1/cameras/{id}/changes/{change}/apply` | 9.3 | empty body; **`200` with the change** (also an idempotent repeat, and a change that ended `failed` after the write started: `verify_mismatch`, `verify_timeout`, `unreachable`, `credentials_refused`, `write_refused`, `vendor_unavailable` are a `200` whose body has `state: failed` and the `failure` code). Errors: `403 forbidden`, `403 changes_disabled`; `404 not_found`; `409 change_in_progress`, `409 proposal_expired`, `409 camera_identity_changed`, `409 camera_replaced`, `409 stale` (change `failed(stale)`, nothing written), `409 mode_forbids`, `409 grant_missing`; `422 feature_not_configurable`, `422 would_break_ingest`, `422 no_change`; `429 vendor_rate_limited`; `503 driver_unavailable` |
| `POST /api/v1/cameras/{id}/changes/{change}/revert` | 9.3, 9.3a (accepts `applied`, and `failed` with `wrote = 1`) | empty body; **`200` with the change** (as above for a failure after the write started). Errors: `403 forbidden`, **`403 changes_disabled`** (9.1 rule 1: the camera is not lent); `404 not_found`; `409 change_in_progress`, `409 camera_identity_changed`, `409 camera_replaced`, `409 drifted` (change `failed(drifted)`, nothing written), `409 not_applied` (the change is not `applied`, a `failed` one is not recoverable or a change applied later is not reverted yet (9.3a), or the re-read matches neither value), `409 mode_forbids`, `409 grant_missing`; `429 vendor_rate_limited`; `503 driver_unavailable` |

A change is returned as `{"id":17,"camera":"cam-a","feature":"service_ports","state":"proposed","before":{...},"after":{...},
"diff":[{"path":"http.enable","before":false,"after":true}],"actor":{"kind":"user","name":"admin1"},"created_at":"2026-12-05T10:00:00Z",
"expires_at":"2026-12-05T10:15:00Z","applied_at":null,"reverted_at":null,"failure":null}` (RFC 3339 as the API's `rfc3339` module; `diff`
at most **64** entries; `failure` the code name). Errors are `{"error":"<code>"}` only (ADR 0009 section 6.3). Every route lands in the
route-table loop test of ADR 0009 section 6.2 (a viewer is `403`, unauthenticated `401`, `HEAD` follows its `GET`).

### 11. Config keys and defaults

> Amended by ADR 0022 (#948): in staging every control of a camera needs it in `lent`; `allow_changes` does not guard the settings that are written directly (ADR 0022 section 5).

| key | default | bounds | meaning |
|---|---|---|---|
| `[cameras] allow_changes` | `false` | bool; `true` is refused in staging (below) | production sets `true` (plan rule) |
| `[cameras] lent` | `[]` | at most 64 valid camera ids; in staging each also in `restream.direct` (below) | a camera staging may change although `allow_changes` is false; **a camera must be lent (or `allow_changes` true) for a revert too** (9.1 rule 1) |
| `[cameras] change_proposal_ttl_secs` | 900 | 60..=3600 | a proposal's life |
| `[cameras] change_verify_deadline_secs` | 120 | 10..=600 | how long apply and revert wait for the camera to answer again |

A `lent` id that is not a valid camera id, a duplicate, or a number out of bounds is a config error at load (typed, no value echoed).
The mode of 8 is ADR 0014's key and is not defined here. **With `service.environment = "staging"` two more are config errors at load** (ADR 0013
Decision 4; the pure checks are in `core::restream`, its Decision 5): `allow_changes = true`, so that one key cannot open every camera to staging; and
a `lent` id that is not in `restream.direct`, because a restreamed camera has no connection to change it through. One test each, and one that
production accepts both. **Amended by #574.**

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
  Baichuan implementation needs captures from a real camera and the owner's approval (5.1; original rule, under the #762 amendment public sources also feed the researcher's note and captures confirm it; the note is from public sources, **Amended by #316**); the camera pin needs an explicit enrolment step.
- Must now be done: the back-references in ADR 0002, 0004, 0006, 0009 and 0016 (done here), and the Downstream tasks below.

## Open risks and follow-ups

1. **The Baichuan wire layout and key derivation are unverified in this repository** (5.1): the crate's first task writes the protocol
   note from captures; if it cannot without reading neolink, it asks the owner (original rule; under the #762 amendment the researcher may read any public source for facts, and asks the owner only for what no source or capture settles).
   **Amended by #316:** the note (`docs/protocols/baichuan.md`) now exists, from public sources, not measured against the owner's
   cameras. It records a confidence per fact and eleven open questions (Q1 to Q11: bytes 13 to 15, level `03`, the channel byte, the
   failed-login status, the first push, `timeStamp`, extra message 37 elements, idle timeout, message 36 replies, status token lists,
   session limit). The codec keeps the disputed values raw and takes the choice as a parameter; the session task (#317) settles each on
   an owner-lent camera, the researcher updating the note and the implementer the driver doc in the same PR.
2. **Connection budget on a cheap camera** (3.4): two vendor sessions plus RTSP main, sub and live are not measured; the first driver task
   measures and, if a camera refuses, lowers the budget to **one** (the configurator waits for the event session to be idle) and records it.
3. **Tapo TLS version and handshake variants are community-sourced** (5.3, 6.2): the default is **TLS 1.3 only**; 1.2 enters only after a
   recorded measurement on a lent camera (Owner action 2), by an amendment that names the camera model.
4. **RSA-1024 handshakes are unsupported** (4.3). **Decision rule:** if the owner's camera needs RSA, a separate ticket proposes a crate (the
   RustCrypto `rsa` line, advisory `RUSTSEC-2023-0071`, patched `>= 0.10.0` in the cached database, which must be re-checked) and needs the
   owner's approval; **this ADR does not authorise it.**
5. **Lockout:** a wrong cloud password retried would lock the account; the rules of 5.3 (4 logins per 60 s, one session per operation, no retry after a refusal) are
   the mitigation, and a refusal needs a human.
6. **Reboot after a write is untested** (ADR 0002 risk 9): 9.3's deadline and "no restore while rebooting" assume it can happen.
7. **A Cloud purpose is hypothetical today** (8.4): E1 to E4 are untested against a real connector until ADR 0014 and a first cloud-backed
   driver exist; the drift test is the only enforcement now.
8. **The service holds a vault write path** (ADR 0006 amendment): a `vault rekey` while `serve` runs must not interleave with a PUT; the
   implementing task reads ADR 0006 section 6 and states how `serve` re-opens (follow-up if it does not).
9. **Plain-text camera protocols** stay plain (ADR 0016 items 15, 21, rows 24 to 26 here).
10. **The mode `full` list and the egress port are ADR 0014's**; a conflict with section 8 is resolved by amending this ADR (ADR 0014 wins on names).
11. **The `restreamed` input of 3.2 is not wired yet.** ADR 0013 Decision 4 says which cameras are restreamed, but neither `plan_drivers` nor
    `[restream]` exists in the code; the task that builds the later of the two passes the input and tests that such a camera gets no driver.
12. **Pin enrolment is trust on first use** (6.3): the stable-twice check catches a changing impostor, not one present from the first
    capture (ARP spoofing on the LAN at enrolment). Mitigations that exist: no password-derived byte before the camera's proof (5.3); a
    mismatch is never auto-repaired and re-enrolment is a separate warned action with a journal line. Residual accepted; a better anchor (a
    fingerprint the camera or its app shows) would replace it if one exists.
13. **Camera identity is the configured host, port and id** (9.5): a DHCP re-assignment to another device with an unchanged configured host is caught only by the stale and drift checks.
14. **The prune trusts the service clock.** `prune(now)` takes the injected `now` (9.5); a clock stepped far into the future would prune
    young terminal rows early. **No ADR bounds the clock today** (ADR 0007 does not), so this is a residual, not a mitigation. What limits it:
    the automatic prune (9.5) deletes only closed `wrote = 0` rows, and `wrote = 1` rows go only by the owner's command; the journal stores `updated_at_ms = max(OLD, now)`, so a step back never wedges a row and a step forward is
    corrected by keeping rows longer, not by deleting them early. A clock-sanity bound would be one shared decision for every prune (a follow-up).
15. **A revert through a vendor-account driver outside `full`, or after the account's deletion, is refused** (9.1 rule 5a). **Owner ruling of
    2026-12-06 ("Accept, refuse revert"), recorded, not open:** the one place the "a harmful change must always be revertible" principle
    yields to the ruling that vendor credentials are used only in `full`. The refusal is `409 mode_forbids` or `409 grant_missing`; the change
    stays `applied`, nothing is written, and the UI shows the message of 9.1; a test per code and a test that no byte reaches a fake camera.
16. **The camera fingerprint key** (`service:camera-fp-key`, 9.5) is a vault entry the service creates; losing the vault loses the key and
    every in-flight and recent change then fails `identity_changed` on its next apply or revert (safe, noisy, recoverable by a new
    proposal), and each camera whose Baichuan or Dahua credential was refused stays off until an admin retry (5.4), since its fingerprint cannot be
    checked; health shows `degraded: fingerprint_key_replaced` (9.5). The same rule covers a staging service with a copy of the production index and its own
    vault. The value is 64 lowercase hex characters; it is created by `serve` only when absent (under the 7.3 lock), and an unreadable vault or a malformed value
    is `FingerprintKeyUnavailable`, never an overwrite.
17. **A revert needs the camera to be lent** (9.1 rule 1; owner ruling): staging restored from a copy of a production index cannot revert a
    production change, and a production camera that was un-lent must be lent again first. A change cannot then be undone by Wardenlens
    while the camera is not lent; the message of 9.1 says so, and the setting can still be undone on the camera itself.
18. **Superseded changes cannot be reverted on their own** (9.2 code 8): the owner reverts the latest change, which restores the value before it
    **and puts the earlier change back to `applied`** (so "each change can be reverted" holds, one step at a time, newest first).
    **A superseded row the owner pruned (`--older-than`, 9.5) is lost for this:** the revert of its superseder succeeds and restores nothing more, so
    Wardenlens cannot go further back. Accepted: only the owner's command prunes it, and keeping it would leave the cap without a remedy (9.5).
    Test: apply B, apply C, prune B, revert C: `reverted`, the camera holds C's `before`, no row becomes `applied`, no error.
19. **A flood of `failed` rows with `wrote = 1` keeps the journal full for up to 30 days** (9.5): the 1-day floor of the cap remedy covers
    `superseded` and `reverted` rows only. It needs an admin and real write attempts against lent cameras at no more than 120 an hour; accepted
    because a failed write is evidence, and lowering the floor for it is a one-line amendment if it ever happens.

## Owner actions

None is applied by this ADR; nothing was installed.

| # | needs the owner's approval (SEC-8) | what | status |
|---|---|---|---|
| 1 | **new direct dependency edges, no new `Cargo.lock` entry:** `aws-lc-rs` 1.19.0 (ISC AND (Apache-2.0 OR ISC)) and `md-5` 0.10.6 (MIT OR Apache-2.0) from `wardenlens-baichuan`, `wardenlens-dahua` and `wardenlens-tapo`, **and `aws-lc-rs` (HMAC-SHA256 and `rand::fill` for the 32-byte key) from `wardenlens-cli` for the fingerprints and the key of 9.5 and 5.4**; `aws-lc-rs` with `default-features = false` and a minimal feature list the task records (4.1a); plus `quick-xml`, `hyper`, `hyper-util`, `http-body-util`, `serde_json`, `tokio`, `bytes` and `getrandom` 0.4.3 edges (all locked, MIT or Apache-2.0). **Amended by #318:** for `wardenlens-dahua` also `secrecy`, `zeroize` and `thiserror` (locked, MIT or Apache-2.0) | the vendor crates | requested |
| 2 | **the two `wardenlens-tls` modes** of section 6 (`camera_enrol_connector`, `camera_pinned_connector`), **TLS 1.3 only**; **TLS 1.2 is not approved**: it needs a recorded `openssl s_client` measurement on a camera the owner lends and a later amendment naming the model. This row also records the one amendment of ADR 0016 section 4 (the enrolment connector): a decision, no crate | #498 | requested |
| 3 | **the descriptor model, the `vendor:` vault id family and the service write** (ADR 0006 section 10 amendment), **and the one extra service-written vault entry `service:camera-fp-key`** (`secret`, 64 lowercase hex characters = 32 random bytes, created by `serve` only when absent, never overwritten, under the per-service lock of 7.3; 9.5 and 5.4) | policy | requested (rulings of 2026-11-28 already cover the intent) |
| 4 | **`cameras.allow_changes` default `false`** and `lent`; **the proposal rates (12 per camera and 120 in total per hour), the 10,000-row cap and the `wardenlens camera-changes prune` command of 9.5 and 9.6** | policy | requested |
| 5 | **a lent camera and an owner-approved LAN capture** for the Baichuan note, the Tapo handshake and TLS version, and the connection-budget measurement (open risks 1 to 3) | tasks, after this ADR | requested |
| 6 | **not requested:** the RustCrypto `aes`, `cfb-mode`, `cbc` and `rsa` crates (4.2, 4.3) | | none |

## Downstream

Ticket edits to mirror (the controller applies them; none is applied here). Epic #17 tasks are not filed yet; **each task carries the
criteria below**. Every task also carries ADR 0016 Decision 8's gate steps where it touches TLS.

| task (new ticket) | what this ADR fixes for it |
|---|---|
| core: `camera::change` and `vendor` | the types, ports and state table of 2 and 9.2 (eight states, `superseded` included with its one exit back to `applied` when its superseder is reverted; expiry at `now >= expires_at_ms`); `plan_drivers` and its catalogue tests 3.3 (a) to (e); `ConfigFeature::code`; the policy 9.1 as a pure function with one test per refusal and a mutation check for each (a removed `?`, a forced-true `allow_changes`), **and one test per (rule, operation) cell including (rule 1, revert) and (rule 4, revert)**; `VendorDescriptor` and its drift test (7.1: the 12-cell `Network` x `tls` x `Transport` enumeration); `mode_permits_vendor_accounts` as an exhaustive `match` with a table test; **the state-table test of 9.3a** (every state, failure code and action triple); `plan_drivers` with the `restreamed` input |
| index: migrations | the DDL of 7.2 and 9.5 (one migration each, append-only), the partial unique index test (two `applying` rows for one camera refused), the structural triggers T0 to T12 and the index `camera_changes_one_applied` of 9.5 with their obligations table (log update aborts; delete of a closed change's log row alone aborts; delete of a non-closed change or its log aborts; a reverted or expired row cannot be updated and a superseded one only back to `applied`; `failed` leaves only into `reverting` with `wrote = 1`; `updated_at_ms` monotonic with the writer storing `max(OLD, now)` and a backward-clock-step test; `wrote` only 0 to 1; the eight columns of T8 frozen once `wrote = 1`; an insert only as a proposal; the orphaned-camera rows), the `superseded` transition and its un-supersede in the revert transaction, the cap-remedy test (1-day and 30-day floors), and the prune (`prune(now, scope)`, 365 d with `wrote = 1`, 7 d with `wrote = 0`, log first) with the +/-1 ms test obligations of 9.5 **and the `serve` expiry sweep and automatic `wrote = 0` prune at start-up and every 24 h (multi-tick test)**, the `wrote`-based cap and `camera-changes prune`, the proposal rates of 9.6, `host_fp` and `wrote` columns, `vendor_pending`, `camera_generations` with its backfill and its bump at every registry writer entry point, the `vendor_uses` cascade test (7.2), `camera_tls_pins`, `camera_driver_refusals` (5.4); **the SQL probes of the 9.5 obligations table (terminal log delete, `failed -> failed`, `wrote` 1 to 0, the out-of-order apply, the recoveries under a newer change, the random search, `INSERT OR REPLACE` on each table, a pruned superseded row, `reverting -> failed(drifted)` with `wrote` kept, and the rest) as Rust tests, and the prune-gate tests**; a read-only open of an older index reports `NeedsMigration` |
| `wardenlens-tls`: camera modes | section 6 in full (1 to 6) |
| `wardenlens-baichuan` | 5.1: the protocol note first; the message subset, limits and timeouts as numbers; `SignalSource` with reset-on-reconnect; `CameraConfigurator` for `ServicePorts`; tests with a fake camera: a truncated frame, `body_len` over the cap + 1 (**Amended by #316**: the cap of the stage, not a fixed 1 MiB), an unknown message id, an XML bomb (depth 65, 4,097 elements), a flooding peer (65 frames/s), a refused login (no retry), a quiet connection then a dead one (liveness) |
| `wardenlens-dahua` | 5.2: Digest (MD5 and SHA-256 vectors from RFC 7616; `auth-int`, `-sess`, `userhash` refused, Basic without the opt-in too (**amended by #318**); `stale=true` answered once), parser limits, liveness, the auxiliary-session lock (3.4), `CredentialsRefused` ends the session and the failed-authentication budget of 5.2 with the camera-credential fingerprint of 5.4 (no byte after a refusal while the fingerprint is unchanged, one attempt after a change or an admin retry) |
| `wardenlens-tapo` | 5.3 and 6: the login budget (4 per 60 s counting every login, read-back reconnects and device-state reads included; propose plus apply fits, `vendor_rate_limited` before the CAS), handshake variants without RSA and **proof-first only** (`UnsupportedHandshake` for RSA and for hash-first, one test each), the lockout rule, limits, pinned transport; first features `privacy_mode`, `person_detection` |
| cli: wiring | the driver registry from `plan_drivers`; **the camera-credential fingerprint and refusal rows of 5.4 and the admin retry route**; **`service:camera-fp-key` created only when absent under the 7.3 lock, with the unreadable-vault and malformed-value tests (`FingerprintKeyUnavailable`, never overwritten) and the flag for a key created over existing fingerprints**; `VendorAccountStore`, `VendorCredentials` (the order of 7.3 with one test per error variant, **a mutation that swaps (1) and (3) fails**) and `ChangeJournal` over vault and index; the **host fingerprint** (9.5) with the re-point test, the per-service vendor-account lock, `vendor_pending` and the start-up sweep (7.3, kill-point tests); start-up resolution of `applying`/`reverting` (9.3, it never writes, `wrote = 0` is `failed(interrupted)` without a read, **never contacts a camera that rule 1 does not allow (a staging copy of a production index: zero connections)**, and a Tapo change outside `full` becomes `failed(vendor_unavailable)`); the mode check at the driver registry |
| API: vendor and change routes | section 10, the route-table rows, the 409 codes, the seeded-secret leak test (7.5), the descriptor-driven UI test (7.4); `GET` never returns a value; **a mode loop: DELETE and GET of accounts and grants succeed in every mode, PUT is `409` outside `full`, on the real paths of section 10** |
| catalogue: `cameras/tp-link/tapo-c110.toml` | its quirk "Wardenlens does not use that API" is replaced by the ADR 0012 text (local API used for settings with the vendor account, events stay ONVIF); **a `configurable = [...]` entry for each feature the Tapo task implements, the matching `ConfigFeature` variants (with `code`s) in core, and the `DriverKind -> [ConfigFeature]` table entry of 3.3 c**; the tests of 3.3 still pass |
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
