# 0014. Operating modes, the egress choke point and PR provenance

- Status: proposed
- Date: 2026-12-12 (revised on 2026-12-12 and 2026-12-13 after the owner's answers and ADR 0015's rounds; every ruling is recorded below)
- Ticket: #345 (epic #343)
- Number: `docs/adr/0014-*` was free on `origin/main` on 2026-12-12 (0013 and 0016 are merged; 0015, Tailscale, is its companion from spike #372).
  **#341 (WebRTC) has no number yet: it takes the next free one at the time it is written.**
- Amends:
  - **ADR 0001** (the merge gate): a fourth status `verify/provenance`, the agent ledger, the allow-list and the provenance check
    (section 9). ADR 0001's "branch protection is unavailable" and "tooling-only enforcement" decisions stand; section 9.7 says what that does to
    the branch-protection requirement.
  - **ADR 0002 section 4** (vendor clouds): a vendor cloud account is available **only in `full`**, opt-in per vendor and per camera,
    credentials in the vault (together with ADR 0012 section 7 and 8), and every connection to it goes through the connector of section 4 here.
  - **ADR 0004 section 8** (crate map: one new adapter crate `egress`; core gains the module `mode`) and **section 9** (the unauthenticated health body
    gains `mode`, owner ruling 2026-11-29; the accept loop gains the inbound admission of section 3 here; `api.allow_cgnat_bind` keeps its meaning).
- Builds on: ADR 0006 (vault kind `host`, the redactor), ADR 0008 section 8 (local or remote class of a client), ADR 0009 (TLS off loopback,
  roles, CSRF, the reserved bootstrap key `mode` of 6.4 and the health field of 6.5), ADR 0012 section 8 (what it asked of this ADR), ADR 0013
  (the restream row), ADR 0016 (TLS provider).
- Defers to: **ADR 0015** (#372, epic #371) for everything about Tailscale. This ADR owns only the mode rows for it.

Examples use only synthetic values: `192.0.2.x`, `*.invalid`, `nvr.example.ts.net`, `owner@example.invalid`, and placeholder model ids. No camera
name, address, hostname, tailnet name or key of any real site appears here (ARCH-7, SEC-6).

## Context

The owner wants to choose one **operating mode** that says which cloud services Wardenlens, and the agents that develop and operate it, may use. The
software must obey the mode at every place where data could leave the host, so that choosing `privacy` and then flipping an individual option cannot
expose recordings, events, credentials or camera details. Three forces shape the design:

1. **Everything that can leak must be found, and must stay found.** Today there are four raw dial sites outside tests (`wardenlens-onvif`
   `transport.rs`, `discovery.rs`; `wardenlens-cli` `commands/health.rs`; the vendored `retina`, which dials by itself) and a `to_socket_addrs`
   in `commands/camera/guard.rs`. Later epics add vendor clouds, backups, notifications, update checks, WebRTC ICE servers and a runtime model API.
   A rule "each feature checks the mode" fails SEC-10 the first time a feature forgets. The check must sit where every connection passes.
2. **The mode must be hard to change by accident or by a stolen session**, and a lowering must take effect within one watch tick (1 s), not at the next restart.
3. **Development agents are part of the data flow.** Cloud agents that operate a deployment see its logs and status. Separately, what lands on
   `main` must be written by models the owner has approved, and commit trailers prove nothing (any holder of the push credential can write them).

Constraints: no `unsafe`, no panics (ERR-1); core is pure (ARCH-1) and ports are generics, never `dyn` (ARCH-3); no host, address or secret in a log
(SEC-6, ADR 0006 kind `host`); GitHub branch protection is not available on this plan (ADR 0001, owner decision 2026-11-22).

## Owner rulings this ADR reflects exactly

| Date | Ruling | Where it lands |
|---|---|---|
| epic #343 | Every option that could leak data is gated by the mode, and the software must provably obey it. Default `privacy`; modes are nested. | 1, 4, 6; "How obedience is proven" in 4 |
| epic #343, #278 | Vendor cloud accounts: opt-in per vendor and per camera, credentials in the vault, **only in `full`**. | row E8, 2.3 |
| epic #343, ADR 0009 | HTTP uses TLS off localhost. | 3 (unchanged; layered under admission) |
| epic #343 | WebRTC stays in scope; this ADR decides the mode TURN/STUN needs. | rows E6, E7 |
| epic #343 | A merged PR is authored by an allow-listed frontier model; local-model agents may assist only. | 9 |
| 2026-11-29 (1) | The running service may call a cloud model API in `agents` and above, opt-in per feature. | row E12 |
| 2026-11-29 (2) | Provenance is tier-based and vendor-neutral (huge, large, medium). Planning and review roles need at least large; the implementer at least medium; the allow-list maps exact model ids to a tier; the gate checks each role's minimum. | 9.2, 9.3 |
| 2026-11-29 (3) | Tailscale peers (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`) are allowed in **every mode, privacy included**; Tailscale coordination and DERP are the one named external dependency in privacy; any other internet-visible exposure needs `full`. | 2.1, 3, row E15 |
| 2026-11-29 (4) | A camera on a public address is allowed in `full`, with a warning; the owner may state per camera that it is IP-restricted, Wardenlens accepts, records and shows that statement in place of the bare warning. | row E2 |
| 2026-11-29 (5) | The mode **is** shown in unauthenticated health (amends ADR 0004 section 9). | 7 |
| **2026-12-12** | **Owner-authored commits are exempt from agent verification and are recorded.** The owner's own commits are allowed under ledger role `owner` and get `verify/provenance` without agent verification. The owner is trusted. Every owner commit is still recorded in the hash-chained ledger. (This closes the one question left open on 2026-11-29.) | 9.4 |
| **2026-12-12** | **No CI-only checks.** Every development test is runnable locally; CI only mirrors `scripts/gate`. This applies to the provenance check: it runs in `scripts/gate`, and a CI or branch-protection status is only a mirror. | 9.6, 9.7 |
| **2026-12-12** | **Allow-list principle (Q1).** Authorship requires a **frontier-class model**; the allow-list is the owner's list of such models, from any vendor (owner comment on #345, 2026-12-12 20:20: "frontier-class authors (Opus 5.5, Fable 5.2, Sonnet 5.5, plus Opus-level models from OpenAI, Google and others)"). Allowed now: `claude-opus-5-5`, `claude-fable-5-2` and `claude-sonnet-5-5` (the owner's comment lists Sonnet 5.5, so the current team, Sonnet implements and Opus verifies, stays valid). Opus-level models of other vendors are allowed; **their ids are not invented here, the owner fills them in at install (#366)**. | 9.2, 9.3 |
| **2026-12-12** | **Mode storage (Q2):** option A, a config ceiling plus a stored effective mode. | 5 |
| **2026-12-12** | **A camera at a tailnet address (Q3) is allowed in every mode.** (Design, not part of the ruling: it is treated like a LAN camera; this reverses this ADR's first draft.) Tailscale is already the named privacy-mode dependency. | 2.1, rows E1, E15 |
| **2026-12-12** | **LAN targets of backup, notification and a model server (Q4):** each keeps its row's named mode. (Design, not part of the ruling: "for now"; admitting a LAN target below that mode later is a table amendment.) | 2.2 notes |
| **2026-12-12** | **Owner identity (Q5): the owner's GitHub account.** (Design decisions, not part of the ruling: that GitHub verifies the account, and that no signature but GitHub's own `web-flow` one is checked, 9.4.) | 9.4 |
| **2026-12-12** | **PRs that touch the enforcement set are merged by the owner (Q6).** (Design: by the owner only.) | 9.3, 9.5, 9.8 |
| **2026-12-12** | **Runtime-model payload classes (Q7) are opt-in.** (Design: per feature, none by default.) | row E12, 6 |
| **2026-12-12** | **After a failed read of the effective mode the service returns to the stored mode automatically (Q8).** (Design decision of section 5, not part of the ruling: on the next good read, with a log line and no audit row.) | 5 |
| **2026-12-12** (ADR 0015 rulings) | Private and internal addresses and the tailnet are allowed in every mode. A public listen address, or a wildcard that covers a public address, is an explicit opt-in that needs `full` and `api.allow_public_bind` (the old-fashioned public web page is supported in `full`). `wardenlens doctor` detects UPnP port mappings (LAN SSDP plus SOAP to the router) in any mode. A Tailscale sidecar is the default deployment. | 3, row E16, row E15 |
| **2026-12-13** (ADR 0015 Q6, Q7) | The Tailscale sidecar runs `tailscaled` in **TUN mode by default** (userspace networking only a documented fallback). On a **host install the proxy listener defaults to a port below 1024** (by a granted capability or socket activation, the owner's words), so an unprivileged local user cannot squat it while Wardenlens is down. Both are **owner rulings of 2026-12-13** (recorded in ADR 0015 as Q6 and Q7); this ADR carries them wherever it names the sidecar or a deployment. *Which of the two ways to bind the port is ADR 0015's design decision (section 7 H): the granted capability; socket activation is not chosen for v1.* | 3, row E15 |
| **2026-12-12** | **Shared account for agents.** Owner comment on #345, 2026-12-12 20:41: "no separate GitHub account for the agents. The controller keeps using the owner's account and token." (The same ruling was given in the controller session in chat; that wording is not quoted here.) The controller host keeps using the owner's GitHub account and token; a separate machine account was considered and declined. | 9.4, residual risk 10 |

## Options and decisions

### 1. The modes

Four nested modes, `privacy` < `agents` < `backup` < `full`. Nesting is the Rust `Ord` of one enum: a mode allows what every lower mode allows. The
default is `privacy`, and the only place the default is constructed is `effective_or_default` (section 5), so there is no second, divergent default.

| Mode | Allows (and nothing else) |
|---|---|
| `privacy` | Cameras (LAN, loopback, tailnet), WS-Discovery on the LAN, UPnP detection by `wardenlens doctor` (LAN only), the local health probe, the staging restream from production (LAN only), self-hosted ICE servers on LAN or tailnet, and inbound clients on loopback, LAN and the tailnet. **No cloud service.** Tailscale's own coordination and DERP traffic (made by the separate `tailscaled` process, not by Wardenlens) is the one named external dependency. |
| `agents` | `privacy`, plus cloud **development and operations agents** that may work on the deployment and see its **redacted operational data** through `scripts/ops` (section 8), plus the running service calling a **cloud model API** for features the owner opted into one by one (2026-11-29 ruling 1). |
| `backup` | `agents`, plus backups to cloud storage (or any non-camera network target) that the owner configures. |
| `full` | `backup`, plus camera-vendor cloud accounts (ADR 0012), cameras on public addresses, public ICE servers, notifications, update checks and inbound internet peers. Everything that leaves the host and is not named for a lower mode is `full`. |

**Rule for anything not named.** A destination that is not a camera and not named for a lower mode in the inventory (section 2.2) needs `full`.
A new row is a change to this ADR's table, reviewed with it; there is no way to add a destination by configuration alone.

**What a mode does not govern.** A mode governs **a deployment and its data**: its recordings, index, vault, config, logs and API responses.
It does not govern cloud agents that work on the **public repository** with no deployment data (the development workflow of ADR 0001: tickets,
branches, PRs, CI). Those run in every mode and are not affected; only the provenance rules of section 9 apply to what they write. It also does not
govern other processes on the host (operating-system updates, time sync, container image pulls, `tailscaled`); see Residual risks 7.

### 2. Peer classes and the egress inventory

#### 2.1 Peer classes: one classifier, ADR 0015's vocabulary

**There is one classifier**, the existing `config::bind::classify(IpAddr) -> BindClass` of ADR 0004 section 9, extended by **ADR 0015 section 3** with two classes (`TailnetV6`, carved out of `UniqueLocal` and tested first, and `Public`, carved out of `Refused`). **ADR 0015 owns those two definitions and the registry list for `Public`; this ADR uses them unchanged.** #346 and #358 call that function; there is no second classifier and no `classify_peer`. The classes, with this ADR's first-draft names in the last column (the draft is gone; the column is only for readers of the first review):

| Class (ADR 0015 / `bind.rs`) | Members | First-draft name here |
|---|---|---|
| `Loopback` | `127.0.0.0/8`, `::1`, IPv4-mapped forms | `Loopback` |
| `Private` | RFC 1918 | part of `Private` |
| `UniqueLocal` | `fc00::/7` except the next row | part of `Private` |
| `TailnetV6` | `fd7a:115c:a1e0::/48` | part of `Tailnet` |
| `Cgnat` | `100.64.0.0/10` | part of `Tailnet` |
| `LinkLocal` | `169.254.0.0/16` (**the cloud metadata address `169.254.169.254` included, not carved out**) and `fe80::/10` | part of `Private`; the metadata address was `Special` |
| `Unspecified` | `0.0.0.0`, `::`, `::ffff:0.0.0.0` | part of `Special` |
| `Public` | global unicast outside the IANA special-purpose registry (ADR 0015 section 3) | `Public` |
| `Refused` | everything else (documentation, multicast, reserved, the embedded-IPv4 forms) | part of `Special` |

To keep the tables short, two **sets** of classes are named (they are not classes and are not in code): **LAN** = `Private` + `UniqueLocal`, and **TAILNET** = `Cgnat` + `TailnetV6`. Nothing classes an address as a tailnet *peer* by its address for admission (section 3: arrival decides); TAILNET is a destination set for egress rows and the class of a bind.

**Decision on `169.254.0.0/16` (link-local).** Class `LinkLocal` is **refused as a peer and as an egress target in every mode**, with one exception: row E16 (the doctor's UPnP query) may reach a gateway that answers from a `LinkLocal` address (and **only** a gateway in the default-route next-hop set, never the metadata addresses `169.254.169.254` and `fd00:ec2::254`, 4.6); **it is the only exception.** E4 (the health probe) does **not** get one: a link-local `api.listen` is accepted by the bind rules (ADR 0004 section 9) but admits no peer at all (a connection to it arrives with the same link-local address as its source on Linux, and ADR 0015 table S refuses a `LinkLocal` source in every mode; ADR 0015 calls such a listener harmless), so a probe to it cannot succeed. `wardenlens health` against a link-local `api.listen` therefore reports `health_unreachable_link_local` (a new reason of the health command; no existing refusal fits) and **does not dial**. **The metadata addresses are refused for every purpose, whatever the mode and the class:** `169.254.169.254`, `fd00:ec2::254` and the Alibaba address `100.100.100.200` (class `Cgnat`, which the TAILNET rows would otherwise allow in `privacy`); step 2a of 4.2 is the mechanism, and its test covers each address for each purpose. Reasons: (1) the range holds the cloud metadata address, a classic server-side request target; one refused class is simpler and harder to get wrong than a one-address carve-out (the guard in `commands/camera/guard.rs` refuses it today for the same reason); (2) a self-assigned address means no DHCP and no router, so a camera or a client there is a fault, and IPv6 `fe80::` needs a scope id that the camera host type does not carry; (3) a UPnP gateway normally answers from its routable private address, and the exception covers the router that does not. **Not changed:** the bind rules of ADR 0004 section 9 (a link-local `api.listen` stays allowed, with TLS); that listener then admits no link-local peer, which is harmless. **Consequence for others:** the link-local entries of ADR 0008's default `live.local_networks` become unreachable (cosmetic), and ADR 0015 (round 2) already refuses a `LinkLocal` source.

An IPv4-mapped IPv6 address is classified by its IPv4 form. A scope id is ignored. `100.64.0.0/10` is one class: **an address alone cannot tell a tailnet peer from an ISP carrier-grade-NAT peer** (ADR 0015 section 4), which is why admission of a tailnet peer is by arrival (section 3), not by address.

The test of the classifier is a table over every registry entry plus the boundary addresses on both sides of each range, and it fails if a class is added without a row (TEST-9). The tasks that change `bind.rs` are ADR 0015's; this ADR adds no class.

#### 2.2 The inventory

**This is the one table every later task tests against.** `EgressPurpose` has one variant per **purpose** (the names in the second column of rows E1 to E12 (E4b and E12b are the second rows of `local_probe` and `runtime_model_cloud`) and E16; eleven variants), and the test that encodes this table holds a
literal copy of it (never `min_mode()` itself, TEST-8). A purpose occupies several rows when the peer class changes the mode (`camera` is E1 and E2, `ice_server` is E6 and E7); the connector picks the row by the
class of the vetted address, and a class that appears in no row of the purpose is **denied whatever the mode**. A row says "through the connector" unless it says otherwise.

| id | Purpose | Minimum mode | Allowed peer classes | Owner (crate or ticket) |
|---|---|---|---|---|
| E1 | `camera`: RTSP, ONVIF, Baichuan, Dahua CGI, Tapo local API, vendor-local (ADR 0002, 0012; ADR 0012's Tapo cloud-account use is `Network::Lan`). A camera at a tailnet address is allowed in every mode (owner ruling 2026-12-12, Q3; that it is "treated like a LAN camera" is design) | `privacy` | `Loopback`, LAN, TAILNET | `ingest` (#352), `onvif` (#351), `baichuan`, `dahua`, `tapo` (ADR 0012) |
| E2 | `camera` (public class): the same, to a camera on a public address | `full` | `Public`; with a warning, replaced by the owner's recorded "IP-restricted" statement for that camera (2.3) | same crates |
| E3 | `discovery`: WS-Discovery probe to the multicast group, TTL 1 (ADR 0004 section 7) | `privacy` | send: the group `239.255.255.250:3702` only; accept replies from LAN only | `onvif` (#351) |
| E4 | `local_probe`: `wardenlens health` to the configured `api.listen` address (a wildcard listen address is probed at loopback, as `health.rs` does today) | `privacy` | the bind classes that are not `Public`: `Loopback`, LAN, TAILNET (a `Cgnat` or `TailnetV6` bind exists only with `api.allow_cgnat_bind` or the Headscale fallback); **never `LinkLocal`** (2.1: `health` refuses it before dialling, `health_unreachable_link_local`); the target is the literal `api.listen` address, never another | `cli` `commands/health.rs` (#353) |
| E4b | `local_probe` (public class): the same probe when `api.listen` is itself `Public` (a public bind exists only in `full` with `api.allow_public_bind`) | `full` | `Public` | `cli` `commands/health.rs` (#353) |
| E5 | `restream_upstream`: staging reads production's live endpoint (ADR 0013); `restream.upstream` is an **IP literal**, checked at config load in every mode; TAILNET and `LinkLocal` are excluded (**this ADR amends ADR 0013's validation, which accepted link-local**; see the notes) | `privacy` | `Loopback`, LAN | `restream` (#328) |
| E6 | `ice_server` (local classes): STUN or TURN server on the LAN or the tailnet (WebRTC, #341) | `privacy` | `Loopback`, LAN, TAILNET | WebRTC crate (#341) |
| E7 | `ice_server` (public class): STUN or TURN server on a public address | `full` | `Public` | #341 |
| E8 | `vendor_cloud`: a camera vendor's cloud service the owner opted into per vendor and per camera (ADR 0012 section 7, 8); the host is exactly in the driver descriptor's `egress` list, TLS only | `full` | `Public` | the first cloud-backed vendor driver (ADR 0012 risk 7); #327 for the UI |
| E9 | `backup`: a backup target the owner configures | `backup` | `Loopback`, LAN, TAILNET, `Public` | the backup feature (not yet ticketed) |
| E10 | `notify`: push or notification delivery | `full` | `Loopback`, LAN, TAILNET, `Public` | the notification feature (not yet ticketed) |
| E11 | `update_check`: a version check; the host is a fixed exact name, TLS only | `full` | `Public` | not yet ticketed |
| E12 | `runtime_model_cloud`: the running service calls a cloud model API for a feature the owner opted into (2026-11-29 ruling 1) | `agents` | `Public` | epic #25 |
| E12b | `runtime_model_cloud` (LAN model server): the same call to a model server on the LAN (owner Q4: LAN targets keep their named modes) | `agents` | `Loopback`, LAN | epic #25 |
| E13 | `dns`: a name lookup by the system resolver for a hostname in a request of **another row**. It is allowed exactly when that row is allowed in the current mode (the mode is decided **before** any lookup); the resolver is the host's own (`/etc/resolv.conf`), which the connector does not choose or classify | the row's mode | the resolver, unclassified (residual risk 1) | `egress` |
| E14 | `cloud_agent_ops`: a cloud agent reads redacted operational data through `scripts/ops` (section 8). **Not a socket of Wardenlens and not through the connector:** it is the operator's tooling | `agents` | n/a | `scripts/ops` (#363) |
| E15 | `tailscaled`: Tailscale coordination and DERP, made by the separate `tailscaled` process (by default in a Tailscale sidecar container running in TUN mode, owner rulings 2026-12-12 and 2026-12-13). **Not a socket of Wardenlens and not through the connector**, and the sidecar's traffic is not the connector's either. The one named external dependency of `privacy` (2026-11-29 ruling 3). A camera dialled at a tailnet address is E1 over this dependency, and may be relayed by DERP | all modes | n/a | ADR 0015 (#372, epic #371) |
| E16 | `doctor_upnp`: `wardenlens doctor` detects UPnP port mappings (ADR 0015 section 11, 2026-12-12): SSDP multicast to `239.255.255.250:1900` (TTL 1), and to `[ff02::c]:1900` (hop limit 1) when the **default route is IPv6**, then SOAP requests to the gateway's control URL. **Every default-route next hop is a gateway** (IPv4 and IPv6) and **the worst result wins** (ADR 0015 section 11). It only asks the gateways; it never creates a mapping | `privacy` (every mode) | send: the SSDP group only. The peers are **the default route's next hops only** (read from `/proc/net/route` and `/proc/net/ipv6_route` **by `egress` itself, the caller passes none**), of class LAN or `LinkLocal` (an exception of 2.1), **never the metadata addresses of 2.1**; **the SSDP reply source and the `LOCATION` literal must equal that gateway's next hop** (zone included), no DNS. Built **only** into the `doctor` connector, never `serve`'s (4.6) | `cli` `doctor` **through the `Connector`** (`datagram` and `connect`, a vetted IP literal; ADR 0015 section 12, #386) |

Notes on the rows:

- **A camera at a TAILNET address (`Cgnat`, `TailnetV6`) is allowed in every mode** (E1 lists TAILNET; owner ruling 2026-12-12). E2 is `Public` only. A camera at a `LinkLocal`, `Unspecified` or `Refused` address is denied in every mode.
- **E5 amends ADR 0013.** ADR 0013 (validation of `restream.upstream`, and its constraint on this ADR) accepted a link-local address, and the owner's comment on #345 of 2026-12-05 listed link-local too. **This ADR departs from that**: `LinkLocal` is refused as an egress target in every mode (2.1), because the range holds the cloud metadata address and a restream upstream is dialled by the connector like any target; a config that loaded a link-local upstream would be undialable, so the **config load refuses it too** (section 6). The classes are `Loopback`, `Private` and `UniqueLocal`. ADR 0013's header says "Amended by ADR 0014" here.
- **A LAN backup target, LAN notification target or LAN model server is not in `privacy`.** `privacy` allows cameras and the rows above; E9 to E12 are named at
  higher modes whatever the class, apart from the classes the rows list. The owner ruled on 2026-12-12 that LAN targets keep their named modes ("for now" is this ADR's design); letting LAN targets into `privacy` later is a new row, which is an amendment to this table.
- **Nothing in the repository fetches certificates (no ACME), telemetry or crash reports.** If one is added it needs a row first.
- E3: replies from any class other than LAN are dropped before parsing; the 64 KiB datagram and reply caps of `onvif` are unchanged.
- **Not egress:** `AF_UNIX` connects (the Tailscale LocalAPI socket of ADR 0015 section 12, `nscd`, `journald`) are local IPC and have no row; and the **production `git` child** of the vault scan (`vault_cmd/scan/git.rs`) is a local process with `GIT_NO_LAZY_FETCH`, pinned in 4.7 and allowed by name in the `strace` layer (4.8).
- **The purpose is chosen by the caller.** Nothing makes a crate call `Connector` with the purpose that matches what it does; a crate that labels a LAN dial `camera` gets `camera`'s row. Code review of every `EgressRequest` site, and the table test of 4.8, are the control (residual risk 12).
- **Redirects.** A client built on the connector never follows a redirect by itself. Each hop is a new `EgressRequest`, so a redirect to another host is
  a new decision (ADR 0012 E2).
- **IP literals and names.** E5's literal is the case the connector handles with no resolver at all. A camera given by name (ADR 0006 `host`) is resolved
  once (section 4).

#### 2.3 The camera on a public address

In `full`, E2 admits a camera whose address is `Public`. The camera record carries one per-camera attribute `ip_restricted` (default false): "the owner
states that this public address answers only from limited source ranges". Setting it is an audited action (an append-only row with actor and time, in the
same style as section 5), it does not change what the connector allows, and the UI and `wardenlens status` show **the recorded statement in place of the
warning** when set, and the warning ("this camera is reachable from the internet") when not. Wardenlens does not verify the statement; it accepts and
records it, as the owner ruled. Below `full` the camera is not dialled: its health is `denied_by_mode` and the refusal names the mode.

### 3. Inbound peers

**ADR 0015 section 3 (tables A, S and L, with the precedence "a refusal wins") is authoritative for every tailnet, arrival, bind and local-address rule, and this ADR does not restate those tables, so that they cannot drift.** #358 and the mode tests implement ADR 0015's three tables over the four modes of section 1 (their columns are this ADR's modes) and the one classifier of section 2.1. What this ADR adds or decides is below; where ADR 0015 and this section differ, ADR 0015 wins, except `LinkLocal`, which section 2.1 decides and ADR 0015 follows.

**Decision.** The accept loop in `wardenlens-cli` (`wiring/http.rs`, ADR 0004 section 9) is the one inbound choke point; every listener, the TLS one included, goes through it. After `accept` and **before any TLS or HTTP byte is read**, it takes four inputs from the socket, none from a header: the **arrival** (`Direct`, or `TailnetProxy` when the connection arrived on `remote.proxy_listen`), the **source class**, the **listener's own class** (**a wildcard listener is `Unspecified`**) and the **local-address class** (the connection's own destination address). It admits the connection only as ADR 0015 section 3 says: **table A first, which also reads one process state, the last funnel reading of the tailscaled probe** (`true`, `false` or `unknown`), then, for `Direct`, **only if table S and table L both admit it; a refusal wins; every class is named in every table, so none falls between rows** (a test enumerates the full product, TEST-9). A refused peer is closed at once, its connection permit returns, and no request counter moves. **A tailnet peer is admitted by arrival, never by source address alone.**

**Table A is ADR 0015's and is not restated here**, including its two rows added in round 3: a `TailnetProxy` connection from a **non-`Loopback` source is refused in every mode**; and **below `full`, a `TailnetProxy` connection is refused while the last funnel read is `true`** (`unknown` keeps admitting; `full` admits). The arrival row is therefore *not* "admit every `TailnetProxy` connection": it defers to ADR 0015 table A for all four modes.

**The funnel rule is ADR 0015 section 1's and is carried, not restated.** Below `full`, while the flag is `true`: new proxy-listener connections are refused at accept (table A); **every request on an already open `TailnetProxy` connection gets a fixed `403 {"error":"funnel_refused"}`**; and **when the flag flips to `true` below `full`, open `TailnetProxy` connections, WebSockets included, are aborted through `ConnectionControl`** (the abort handle of ADR 0004 section 9). **The flag is `true` when any funnel-enabled handler, at any path, targets the `remote.proxy_listen` port**; a handler aimed at another Wardenlens listener port does not set the flag but is a **separate error finding** in `wardenlens doctor` (ADR 0015 sections 10 and 11), raised even when the flag is `true`. `unknown` and `false` admit; `full` admits.

**What this ADR adds to those tables.**

- **`LinkLocal` is refused as a source in every mode** (section 2.1): the `LinkLocal` row of table S is "refuse" in all four columns.
- **The mode columns are the four modes of section 1**, and the rule "a public peer, or a tailnet source on a listener that is not tailnet-bound, needs `full`" is ADR 0015's, not a second rule. In `full`, a `Public` **local address** is admitted **only with `api.allow_public_bind`**; without it the connection is refused (table L). A local address of class `Refused` or `Unspecified` is refused in every mode.
- **A `Loopback` source is `Local` only because `live.local_networks` lists it** (ADR 0015 section 4's fallback rule; the sidecar's configuration omits loopback). Admission is separate from the live class: admission decides *whether* a peer is served, the live class decides *which transport* (ADR 0008 section 8 is unchanged and orthogonal; a tailnet peer is `Remote` and gets fMP4 over `wss`).
- **Tailnet peers in every mode** is the 2026-11-29 ruling; **a bare `100.64.0.0/10` or tailnet-IPv6 source on any other listener, a wildcard included, is refused below `full`**, so a LAN host cannot claim to be a tailnet peer.

**Rules this ADR carries (all ADR 0015's).**

- **The recommended remote path is `tailscale serve` to a loopback proxy listener, `remote.proxy_listen`** (plain HTTP, loopback only, never the same port as a covering `api.listen`), **with the Tailscale sidecar as the default deployment, running `tailscaled` in TUN mode** (owner ruling 2026-12-13, ADR 0015 Q6); a host install gives the proxy listener a **privileged port by default** so an unprivileged local user cannot squat it (owner ruling 2026-12-13, Q7); that the port is bound through a granted capability, and socket activation is not chosen for v1, is **ADR 0015's design decision** (section 7 H). **A direct tailnet bind is only the Headscale fallback.** The proxy listener **never reads `X-Forwarded-*`**, and with `remote.access = "tailscale"` config load **refuses a loopback entry (or the proxy listener's address) in `api.trusted_proxies`**. Any other trusted proxy, such as a LAN reverse proxy, keeps ADR 0008 section 8 for the live class, **and ADR 0015 rule F (section 3) applies to its forwarded client address**: below `full` a forwarded `Public`, `Cgnat` or `TailnetV6` client gets a post-header `403 {"error":"forwarded_client_refused"}`, and a forwarded `LinkLocal`, `Unspecified` or `Refused` client gets it in every mode; **and so does a request whose forwarded client cannot be determined for a header reason** (a malformed `X-Forwarded-For` entry, more entries than `MAX_FORWARDED_ENTRIES`, a `Forwarded` header present, or `X-Real-IP` without `X-Forwarded-For`), below `full`, since otherwise an internet client could send a junk header through an appending proxy and be admitted in `privacy`. This ADR does not restate the rule. A reverse proxy that forwards no client address makes its own address the only one seen, so a public reverse proxy on the same host can weaken `privacy`; the ADR cannot prevent that (Residual risk 4).
- **Public listening.** Internal addresses and the tailnet are allowed in every mode. A public listen address, or a wildcard that covers a public address, needs **`full` and `api.allow_public_bind`** (and `api.allow_unspecified_bind` for a wildcard), with TLS. A **static public address is refused at config load**; **a wildcard is judged at serve start, before any bind, from the interface addresses of the process's own network namespace**, by ADR 0015 section 2's pass-list: a wildcard that covers only private or tailnet addresses is accepted in every mode, **one that covers a `Refused` or `Unspecified` address is refused in every mode (never relaxed by `full`)**, one that covers a `Public` address needs `full` and the key, and a wildcard that cannot be judged is refused with `WildcardUnjudged` (fail closed; the causes are an unreadable interface list, one over the size cap, an empty one, or a `host LOCAL` prefix route that spans classes; in `full` it is accepted only if `api.allow_public_bind` is also set; ADR 0015 section 2 row 1 owns the rule). The old-fashioned public web page is supported in `full`.
- **`api.allow_cgnat_bind` is not mode-gated** and not implied by `remote.access`; it is the explicit statement that a bound `Cgnat` or `TailnetV6` address belongs to a VPN (the Headscale fallback) and now also covers `TailnetV6`. It is listed `no-egress` (section 6). The bind rules, the TLS rule of ADR 0009 section 8.1 and this admission are independent layers: a connection must pass all of them.
- **A lowered mode applies within one watch tick (section 5), to the next `accept`, and an already admitted connection that is no longer admitted is closed** through the per-connection abort handle of ADR 0004 section 9 (`ConnectionControl`: GOAWAY, then a hard close; it reaches an upgraded WebSocket as well). **Rule F is per request, but a connection outlives a request** (a proxied WebSocket, a kept-alive HTTP/2 connection). So the accept loop **records, on each connection admitted through a trusted proxy, one value: the worst forwarded-client class it has admitted on that connection, or `Undeterminable`.** `Undeterminable` is a connection-record value, not a `BindClass`; it stands for a malformed or over-long `X-Forwarded-For`, a `Forwarded` header present, or `X-Real-IP` alone, which ADR 0015 rule F admits only in `full`. **Every recorded value needs `full`** (`Public`, `Cgnat`, `TailnetV6`, `Undeterminable`); a connection whose forwarded clients were all admitted in every mode records nothing. On a lowering below `full` the accept loop aborts every connection with a recorded value, through `ConnectionControl`. A long-lived WebSocket from a `Public` client through a LAN reverse proxy, admitted in `full`, is therefore closed within one tick of a lowering, like the funnel case. **Register, then re-check, as in 4.2 step 5:** an accepted connection is inserted into the connection registry first, then the mode watch is re-read under the registry lock, and it is aborted at once if it is no longer admitted, so an accept racing a sweep cannot survive. Tests: a proxied `Public` WebSocket in `full`, lowered to `agents`, closed within a tick; a proxied WebSocket for an undeterminable client (each of the three causes) in `full`, lowered to `privacy`, aborted within a tick; an accept racing a lowering (the registry sees it, or the re-read does).
- **WebSocket over the internet.** The owner's Phase 2 ruling (controller session, paraphrased, not a #345 comment): live video is HTTP on the LAN and the event WebSocket may be reached over the internet. This ADR gives it no rule of its own: a WebSocket is an ordinary `Direct` connection judged by ADR 0015 tables S and L. A `Public` source needs `full`; `api.allow_public_bind` is needed only when the listener or the local address is itself `Public` (ADR 0015 section 3); and a lowering aborts it as above.

### 4. The choke point

**Options.**

1. A mode check inside each feature. Rejected: SEC-10 (one forgotten feature leaks), and nothing can prove the set of features is complete.
2. A network namespace or host firewall only. Rejected as the only control: the process cannot prove it from inside, the unprivileged test cannot
   build one here (an unprivileged user namespace is refused on this host: UNMEASURED elsewhere), and the firewall knows addresses, not purposes. It is a sound **additional** deployment
   hardening (Consequences).
3. **A purpose-first connector (chosen).** A pure policy and one port in core; the only code that creates an outbound socket is one adapter crate.

**Decision.**

**4.1 Core (ARCH-1, ARCH-3).** A new pure module `wardenlens_core::mode`:

- `Mode` (derives `Ord`; `FromStr` and `Display` over exactly the four lowercase names; no `Default` impl, section 5);
- the classifier `classify -> BindClass` of 2.1 (ADR 0015 adds `TailnetV6` and `Public`; this module adds none) and the `Arrival` input of section 3;
- `EgressPurpose`, one variant per purpose of rows E1 to E12 and E16 (eleven variants). E13 (`dns`, a step of another purpose's request), E14 and E15 (not sockets of Wardenlens) are table rows with no variant; the table test covers every row (E1 to E16, with the second rows E4b and E12b);
- the pure `decide(mode, purpose, class) -> Decision` with `Allow`, `DenyMode { needed }` and `DenyClass`;
- `EgressRequest { purpose, host, port }` (host is the core camera host type: a name or an IP literal) and `EgressError`;
- the port `Connector`, written per ADR 0004 section 1 (generics, `impl Future + Send`, an associated stream type, never `dyn`): `connect(request) -> stream`,
  `approve(request) -> ApprovedAddr` (a **lease**, for a library that dials itself, 4.6), and `datagram(request, arm, interface) -> socket` (UDP, 4.6; the arm is `discovery` or `doctor_upnp`). `ApprovedAddr` holds the vetted `SocketAddr`, the (purpose, class) of the row that admitted it and a **revocation handle** into the registry of 4.4; it cannot be built outside `wardenlens-egress`.

**4.2 The order inside one request (each step is a test; section 4.7).**

1. **Decide by purpose, before DNS.** If **no row of the purpose** allows the current mode, refuse. No resolver call, no socket.
2. **Resolve once.** An IP literal needs no resolver. A name goes to one injected `Resolver` (production: `tokio::net::lookup_host`; tests: a fake) under a deadline, at most **16
   answers**. More than 16 answers is a refusal, not a truncation (a truncated list hides an answer the policy never saw). Zero answers is a refusal.
2a. **Metadata deny set, before `decide`.** Every literal or resolved answer is compared with a literal deny set, `169.254.169.254`, `fd00:ec2::254` and `100.100.100.200`, for every purpose and every mode (`decide` sees only a class, so this cannot live in it); a match refuses the whole request as `deny_class`, and the error names the cause `metadata`, never the address. A step test per address per purpose.
3. **Classify every answer and refuse if any answer fails.** `decide(mode, purpose, class)` must return `Allow` for **every** answer. A name that resolves to a camera address
   *and* a public address is the signature of rebinding or split-horizon tricks; connecting to "the good one" would let an attacker flip the order next time. Refusing the whole
   lookup is deterministic, and the error names the cause (the class of the first failing answer, never the address; ERR-6).
4. **Connect only to a vetted address.** The connector dials only addresses from step 3, in answer order, under one total deadline, and **never re-resolves**. A reconnect is a new request
   that starts again at step 1, so a mode lowered between attempts, or an answer that changed, is honoured.
5. **Register, then re-check.** The connection (or the `ApprovedAddr` lease) is **inserted into the registry first (4.4), and then the mode watch is re-read while the registry lock is held**; if the row it was admitted under no longer allows the published mode, it is closed and the request fails. A lowering that publishes between step 1 and registration therefore either sees the entry (and sweeps it) or is seen by the re-read; there is no gap in which neither happens. The accept loop does the same for an accepted connection (section 3).
6. **Log one `egress` event per decision**, without a host (4.3).

**4.3 What is logged.** One `tracing` event `egress` per decision with exactly: `purpose` (the id of 2.2), `camera` (the inventory id, when the purpose has one; ids are not secrets and
already appear in logs), `decision` (`allow`, `deny_mode`, `deny_class`, `deny_answers`), `needed` (the mode, on `deny_mode`) and `class` (the class, never the address). **Never a host, an
address, a port, a URL, a path or a credential** (SEC-6; ADR 0006 `host` kind values are exactly what its scanner looks for). The test feeds a synthetic name and a synthetic address through
every row and asserts neither string, nor any rendering of it, appears in the captured output.

**4.4 Live connections and a lowered mode.** Every stream the connector returns, **every datagram socket it returns (the E3 and E16 arms, and the UDP sockets of the #341 ICE path)** and every `ApprovedAddr` lease, is registered in a bounded registry **keyed by the (purpose, class) of the row that admitted it** (not by purpose alone: `camera` and `ice_server` keep an allowed row in `privacy` for their local classes, so only the class tells a public camera from a LAN one). When the mode watch (section 5) publishes a lower mode, the connector shuts down every registered entry whose admitting row no longer allows the new mode, logs one `egress_revoked` event per (purpose, class) with a count, and removes the registrations. Cameras at `Loopback`, LAN and TAILNET addresses survive a lowering to `privacy` (E1 stays allowed); **a camera at a `Public` address (E2) and a TURN server at a `Public` address (E7) are closed on a lowering from `full`, within one watch tick** (a test per row: open in `full`, lower the mode, assert closed, and assert the LAN one stays open). The registry is bounded by the connection caps and is empty after 10 000 open/drop cycles (a test).
**The lease reaches retina.** The stream retina dials is retina's own, so the registry holds the lease's **revocation handle**: `ingest` keeps its `ApprovedAddr` for the whole session and gives the supervisor's abort hook (the session task's cancellation) to the handle; a revocation cancels the session. **retina's own teardown is not under the supervisor, and is closed separately** (round-2 adversary probe `retina-teardown`): on a session drop retina spawns a TEARDOWN task that dials `presentation.base_url`, taken from the camera's `Content-Base` header, retries on fresh connections for a camera-chosen time under `TeardownPolicy::Auto`, and carries credentials; a camera could therefore make Wardenlens dial any address, triggered by the revocation itself. So `ingest` **sets `TeardownPolicy::Never`**, which the round-3 probe showed closes the dial for both `Content-Base` and `Content-Location` (retina returns before it spawns the task). **The cost:** a LIVE555 2016 camera with the TCP bug flaps until its session timeout after each reconnect, because its old session is never torn down. `ingest` also **compares the public `control()` authority of each stream with the approved address, with the default port filled in** (the `url` crate has no RTSP default port); a mismatch, or a stream with no control URL, is a **logged finding (warn, fixed reason `foreign_base_url`), not a refusal**: an E2 camera behind a port forward or a Docker port mapping legitimately reports its own address (LIVE555 builds `Content-Base` from its local address), and SETUP and PLAY with such a URL go over the existing connection and dial nothing. `ingest` cannot read `Content-Base` or `Content-Location` themselves (retina keeps `presentation.base_url` private; owner ruling 2026-11-29 (4) allows the public-camera case this would otherwise refuse). A reconnect is a new `approve` request that starts at 4.2 step 1 with the mode of that moment (the old lease is never reused). The window between `approve` and retina's dial is covered by step 5: the lease is registered before it is handed out, and `ingest` must not dial after the handle reports revoked.

**4.5 The crate.** A new adapter crate **`wardenlens-egress`** depends on **core only** (plus `tokio` and `socket2`, already in the lock) and **only `cli` depends on it**; every other crate
receives a `C: Connector` generic from `cli`, exactly like `api` receives its stores (ADR 0004 section 8). It holds `TokioConnector`, the production `Resolver`, the registry and the
datagram path. The crate map of ADR 0004 section 8 gains the row

| egress | The only crate that creates an outbound inet socket or resolves a name: `TokioConnector` for core's `Connector` port, the production `Resolver`, the revocation registry (*added by ADR 0014, #345*) | core |

and the rule: *only `cli` depends on `egress`*. The mechanical check is a `cargo metadata` test in `scripts/tests` (a dependency-edge assertion). Whether a `deny.toml` `wrappers` ban can
say the same for a workspace crate was not measured here (UNMEASURED); the metadata test does not depend on it.

**4.6 retina and UDP.**

- **retina is dialled by an approved IP literal (chosen), with a small patch: two lines plus one `SessionOptions` field carrying the approved `SocketAddr` (a #352 task, both lines below).** `wardenlens-ingest` asks `Connector::approve` (purpose `camera`) for an `ApprovedAddr` lease and keeps it for the session (4.4), then gives retina an RTSP URL
  **whose host is that IP literal**, with the **TCP interleaved transport only** (`ingest/src/session.rs` already selects `Transport::Tcp`; retina then binds no UDP socket). In the vendored
  `third_party/retina/src/tokio.rs`, `Connection::connect` with an IP-literal host takes the `Host::Ipv4` or `Host::Ipv6` arm, which dials the address with no lookup (read on 2026-12-12; the
  `Domain` arm and `connect_bound`'s `lookup_host` are then unreachable, and the teardown path is closed separately, in 4.4). Credentials stay out of the URL (existing rule).
  **Alternative, not chosen:** extend `third_party/retina-0.4.22.patch` so retina accepts a connected stream, which makes retina unable to dial at all, at the cost of a larger patch against
  an upstream the project wants to drop the patch for (ADR 0002 section 13). It is the fallback if the pin test below ever finds a new dial site.
- **The RTSP URL is buildable only from an `ApprovedAddr`, as a type.** `ingest` has one function that builds the `url::Url` for retina, and it takes `&ApprovedAddr` and nothing else; the retina session entry points (`retina::client::Session::describe` and the other constructors that take a URL; the exact list is measured by #352) are in `disallowed-methods` (4.7) **except in that one function** (a pinned `#[expect]`). So a hostname URL cannot reach retina by a lint-clean path. **The same function builds the transport, and `Transport::Udp` is never built** (a test; retina's UDP SETUP sends to the `Transport source=` address the camera names). **The belt to those braces is a line in `third_party/retina-0.4.22.patch` making `Host::Domain` an error in `Connection::connect` and `connect_bound`** (so even a missed call site cannot resolve and dial a name). **That patch line is a downstream task of #352 and is not made here**; **a second line of the same patch, also a #352 task, goes in `RtspConnection::connect` itself, the one place retina opens a connection, and refuses any target other than the approved `SocketAddr` that `ingest` passes in** (defence in depth behind `TeardownPolicy::Never`; SETUP and PLAY reuse the open connection and are not touched); the pin test of the next bullet then pins the patched `Domain` arm too.
- **retina is not linted** (it is not a workspace member). The control instead is a **dial-site pin test**: a tooling test scans `third_party/retina/src` and asserts the exact set of
  `TcpStream::connect`, `lookup_host`, `TcpSocket` and `UdpSocket` sites, with a count, and **also pins the callers**: of `RtspConnection::connect` (today `client/mod.rs:1788` and `client/teardown.rs:167`), of `crate::tokio::Connection::connect`, and every `tokio::spawn` under `client/`; it fails on any new site, caller or spawned task (a pass-list, SEC-10); the patch file is reviewed as an enforcement file.
- **UDP discovery.** `Connector::datagram` takes the **outgoing interface** (`IP_MULTICAST_IF` for IPv4, `IPV6_MULTICAST_IF` for IPv6) and an **arm**, and returns a socket with TTL 1 whose pass list has two arms. **Arm `discovery` (E3):** `send_to` accepts **only** the WS-Discovery group `239.255.255.250:3702`, and `recv_from` drops any datagram from a source that is not in LAN before the caller sees it. **Arm `doctor_upnp` (E16, ADR 0015 section 11, #349):** `send_to` accepts **only** `239.255.255.250:1900` and `[ff02::c]:1900`, and `recv_from` accepts **only** a datagram whose source is **in the default-route next-hop set that `egress` reads itself** (`/proc/net/route` and `/proc/net/ipv6_route`, ADR 0015 section 11; the caller passes no address), of class `Private`, `UniqueLocal` or `LinkLocal`, **for this arm only** (the zone rule is ADR 0015's). **The same set gates the arm's TCP**: a `connect` with purpose `doctor_upnp` is allowed only to an address in the next-hop set, **and the metadata addresses of section 2.1 (`169.254.169.254`, `fd00:ec2::254`, `100.100.100.200`) are refused for this purpose explicitly**, whatever the routing table says. A UDP source address can be spoofed on the LAN, so the real control is ADR 0015's check that the `LOCATION` literal equals the next hop; the source filter only removes noise. **"Never run by `serve`" is enforced by construction:** `TokioConnector` is built with a set of arms, `serve` builds it **without** the `doctor_upnp` arm, only `commands/doctor` builds the arm, and a table test asserts that a connector built the `serve` way refuses `doctor_upnp` in every mode and for every class (a caller cannot claim the purpose by labelling a request). Each arm is a literal pass list in `wardenlens-egress`, and a socket opened for one arm cannot use the other's destinations or sources; a table test covers every (arm, destination, source class) cell (datagram rows are keyed by that triple, and the E3 and E16 rows of 4.8 are tested through it: a multicast destination other than the arm's is `Refused`), including a `doctor_upnp` socket sending to port 3702 and a `discovery` socket sending to port 1900 (both refused). The own-address probe in `commands/camera/guard.rs` (`UdpSocket::bind`, production code in `cli`) sends nothing, but the lint of 4.7 bans the bare `bind`, so it **calls the egress helper** (a `SocketAddr` argument); its name resolution moves behind the connector's `Resolver`.

**4.7 The lint list.** `clippy.toml` gains a `disallowed-methods` (and `disallowed-types`) list. **Measured on 2026-12-12** in a throwaway crate (synthetic code, offline, `cargo 1.100.0`; the
crate and its `target/` were deleted): every path below produced `clippy::disallowed_methods` at its call site, and a call carrying `#[expect(clippy::disallowed_methods, reason = ...)]` was
suppressed with no unfulfilled-expectation warning.

```
std::net::TcpStream::connect          std::net::TcpStream::connect_timeout
std::net::UdpSocket::connect          std::net::UdpSocket::send_to       std::net::UdpSocket::send
std::net::ToSocketAddrs::to_socket_addrs
tokio::net::TcpStream::connect        tokio::net::TcpSocket::connect
tokio::net::UdpSocket::connect        tokio::net::UdpSocket::send_to     tokio::net::UdpSocket::send
tokio::net::UdpSocket::try_send_to    tokio::net::UdpSocket::try_send
tokio::net::UdpSocket::poll_send_to   tokio::net::UdpSocket::poll_send
std::net::TcpListener::bind           std::net::UdpSocket::bind          (allowed only in the one SocketAddr helper)
tokio::net::TcpListener::bind         tokio::net::UdpSocket::bind
url::Url::socket_addrs                (resolves names; measured: flagged by the round-3 lintprobe, cargo 1.100.0)
tokio::net::TcpSocket::listen         socket2::Socket::bind              socket2::Socket::listen   (allowed only in the two helpers)
tokio::net::lookup_host
socket2::Socket::connect              socket2::Socket::connect_timeout   socket2::Socket::send_to
socket2::Socket::send_to_with_flags   socket2::Socket::send_to_vectored  socket2::Socket::send_to_vectored_with_flags
socket2::Socket::sendmsg              (MSG_FASTOPEN opens a TCP connection from sendmsg)
std::process::Command::new            tokio::process::Command::new       (a child can dial anything)
retina session entry points           (the list is measured by #352; allowed only in the one ingest function of 4.6)
disallowed-types: hyper_util::client::legacy::connect::HttpConnector   (it dials and resolves by itself; measured)
                  hyper_util::client::legacy::connect::dns::GaiResolver   (resolves by itself; not measured)
```

**Binding sends nothing, but a bind given a host name resolves it inside the library (`ToSocketAddrs`), where no lint sees the call** (the adversary's `lintprobe` measured the claim of round 2 false). So `std::net::TcpListener::bind`, `std::net::UdpSocket::bind`, `tokio::net::TcpListener::bind` and `tokio::net::UdpSocket::bind` are **in `disallowed-methods`** and allowed only in **two `SocketAddr`-typed helpers**, each under a `#[expect]` that the tooling test pins by file and count: one in `wardenlens-egress` (UDP sockets and `tokio::net::TcpSocket`; production code such as `guard.rs`'s own-address probe calls it) and one in `crates/wardenlens-cli/src/wiring/http.rs`, the file that owns the accept loop (listeners; `commands/serve.rs` calls it). `tokio::net::TcpSocket::listen` and the socket2 `Socket::bind` and `Socket::listen` are listed too, and allowed only in these helpers (a raw `TcpSocket::bind().listen()` would otherwise build a listener outside the inbound choke point). **`url::Url::socket_addrs` is listed too** (it resolves names, and `ingest` depends on `url`). A `&str`, `String` or `(&str, u16)` cannot reach a helper that takes a `SocketAddr`. **The poll forms of the UDP sends are listed here** (`poll_send_to`, `poll_send`), so the equality test between this list and `clippy.toml` holds from the first commit; #354 also checks each listed
path with its scratch-crate test (TEST-8): the measurement above covered `send_to`, `connect` and `lookup_host`; the others are the same mechanism but not each measured. Only `wardenlens-egress` may carry
a non-test `#[expect(clippy::disallowed_methods, reason = ...)]`, **with pinned exceptions listed by file and count in the tooling test, recounted so that it passes on the tree #354 produces**: the two bind helpers above (one in `wardenlens-egress`, one in `wiring/http.rs`); the vault scan's `git` spawn (`crates/wardenlens-cli/src/vault_cmd/scan/git.rs`, the one non-test `Command::new`; it runs a local `git` with `GIT_NO_LAZY_FETCH` and cannot reach a network by design), the one `ingest` function of 4.6, and the e2e crate's test-support sites, pinned by file and count: the browser and shell launchers (`crates/wardenlens-e2e/src/discover.rs` and `launch.rs`) and the binds of `listeners.rs` (lines 83, 184, 242) and `server.rs` (line 112); test files that dial loopback fakes carry a file-level one. A tooling test asserts the `clippy.toml` list equals the list in this ADR and
fails on any non-test `#[expect(clippy::disallowed_methods` outside `crates/wardenlens-egress/src` and the files listed above. **This is a lint, not a boundary:** it sees a `Command::new` but not what the child does, code in non-linted dependencies (retina is covered by 4.6's type, patch and pin test), or `unsafe` (forbidden anyway); the `strace -f` layer of 4.8 is what sees a child. **The `doctor_upnp` arm of 4.6 changes nothing in this list:** the `send_to` calls for both arms sit inside `wardenlens-egress` (under its `#[expect]`), and `wardenlens doctor` and `onvif` call only `Connector::datagram`, never `send_to`. The lint list is **a pass-list of known dial paths, not a proof that no other exists**; 4.8 says what else covers the gap.

**4.8 How obedience is proven (the owner's "provably").** Four independent layers, each local and in `scripts/gate`; none is a claim about code that is not covered:

1. *By construction*: only `egress` may create an outbound socket (lint 4.7, plus the dependency-edge test and the retina pin test).
2. *Table test*: every (mode, purpose, class) cell of 2.2 against the literal table (denied cells: zero resolver calls and zero accepts on a loopback fake; allowed cells: exactly one accept,
   the positive control). `EgressPurpose` variants and rows must match in both directions. **An invariant test over the table: no purpose allows `Public` in `privacy`** (the lowest mode with a `Public` cell is `agents`, E12).
3. *Binary harness* (#362): `wardenlens serve --log-format json` per mode, with loopback fakes for each non-camera row; a row whose feature does not exist yet is `pending(#ticket)` and asserts zero accepts.
4. *Syscall audit* (new in this ADR): the same serve runs under `strace -f -e trace=connect,sendto,sendmsg` and the test fails on any destination that is not a harness fake, the fake camera or
   the resolver. This is independent of the connector, so it also covers retina, any library and any child process. **Two sockets are not egress and are on its allow-list by name:** the production `git` child of the vault scan (local, no network by design) and `AF_UNIX` connects (the Tailscale LocalAPI socket of ADR 0015 section 12, `nscd`, `journald`), which are local IPC. Hence 4.5's "only `egress` creates an outbound socket" means an **inet** (`AF_INET`, `AF_INET6`) socket. Feasibility measured on 2026-12-12 with a Python probe (`strace 6.19`, `ptrace_scope` 1, synthetic
   `192.0.2.x` targets): the destinations of `connect` and `sendto` appear in the trace of a child. **`serve` under `strace` was not measured** (UNMEASURED; #362 measures it, and the test is skipped
   with an explicit message when `strace` is absent, and fails instead when `WARDENLENS_REQUIRE_STRACE=1`).

### 5. Mode storage and change

**Options.**

- **A (chosen): a config ceiling and an effective mode in the index.** `[mode] max` in the host-owned config file (default `privacy` when absent) is the most the deployment may ever run in. The **effective mode** lives in the
  index and is changed only by `wardenlens mode set` or the admin API, never above the ceiling. Raising needs two deliberate acts in two places (edit the host file, then change the mode); a stolen
  admin session can change the mode only up to the ceiling.
- B: one config key `mode`. Rejected: a file edit changes the mode with no confirmation and no audit, the API cannot change it, and a downgrade has no moment at which it is recorded.
- C: the config key plus an acknowledgement in the index. Rejected: two sources of truth, and the API could only lower the mode.

**Decision: A.** (Owner ruling 2026-12-12.)

- **Fresh install.** No `[mode]` section, no index row: ceiling `privacy`, effective `privacy`. `effective_or_default(store)` is the **only** function that supplies the default.
- **Change.** `wardenlens mode set <mode>` asks the operator to **type the mode name** on a TTY, or takes `--confirm <mode>` without one; the confirmation must equal the requested mode
  name byte for byte (case, whitespace and look-alikes fail). The admin API `PUT /api/v1/mode` takes `{"mode":"...","confirm":"..."}`, is `Admin` role with CSRF `Always` (ADR 0009 route table), and the same
  pure `plan_change(current, requested, ceiling, confirmation)` decides in both, **and is evaluated again inside the write transaction** on the `current` mode read there (a concurrent change makes the earlier read stale: the audit row's `from` and its disabled list come from the transaction's read, and a request that has become `no_change` or `above_ceiling` is refused). A raise above the ceiling is `409 {"error":"above_ceiling"}` (CLI exit 2, naming `mode.max` and the needed mode);
  a confirmation mismatch is `422 {"error":"confirmation_mismatch"}`; the same mode is `409 {"error":"no_change"}`; none of them writes anything. The mode refusal of other routes is the
  `409 {"error":"mode_forbids"}` that ADR 0012 section 8 provisionally named; this ADR confirms the name.
- **Audit.** `apply` writes the new state and one append-only `mode_changes` row in **one transaction**: time, from, to, actor kind (`cli`, `api`, `config_ceiling`), an actor reference (the numeric uid for
  `cli`, the principal id for `api`, never a token or a name from the environment), and the list of "purpose (class)" pairs the change disabled. The table has triggers that refuse `UPDATE` and `DELETE`. Every change is
  audited; a read of a corrupt `mode_state` row is a typed error and **never yields a mode** from that row (no guess, and never a higher one); the watch below turns it into `privacy`. **`mode_state` that disagrees with the `to` of the latest `mode_changes` row is corrupt** and counts as `privacy`.
- **Lowering a mode (a downgrade).** (a) The new mode applies to the **next decision after the watch publishes it, within one watch tick (1 s, or at once on SIGHUP); `mode set` and `PUT` reply before `serve` has applied it, and the reply says so**; (b) the connector closes live connections admitted under a row (purpose and class) that no longer allows them (4.4), including the ones retina holds through an `ApprovedAddr` lease, and the accept loop closes
  connections that are no longer admitted, including a proxied connection by the class of its forwarded client (section 3); (c) the command and the API reply **list exactly what it disabled as "purpose (class)"** (a row, E1 to E16, that allowed before and does not after, in table order: `camera (Public)` and `ice_server (Public)` are listed on a lowering from `full`);
  (d) features whose data is kept are made **inert, not deleted** (vendor accounts, grants and vault entries stay; ADR 0012 section 8.2, where `DELETE` and `GET` keep working in every mode); (e) config keys now above the mode
  do **not** stop a running service, but `status`, health and the log say which keys exceed the mode, and a restart refuses with exit 2 (section 6). A raise closes nothing.
- **If the file ceiling is below the stored effective mode** (the file was edited), `serve` applies an **audited, persisted downgrade**: actor `config_ceiling`, the stored mode set to the ceiling, the disabled list logged, all in **one write transaction**. This happens **at start, and on every watch tick and every mode `PUT`** (the ceiling file is re-read each time; a failed read counts as a failed read of the mode). A stored mode above the file ceiling **at any read** is treated the same way, so a `wardenlens --config <other file> mode set` that stored a mode above the real ceiling is corrected at the next tick, and raising the file later raises only the ceiling, never the stored mode (the second act is still needed). For a `PUT`, `current` is the stored mode **after that clamp**. Test `ceiling_lower_then_raise_without_restart`: lower the file, tick, raise the file; the published mode stays lowered and exactly one `mode_changes` row (`config_ceiling`) exists.
- **How a running service learns of a change.** `wardenlens mode set` is another process (it works while `serve` runs: SQLite WAL, no process lock). `serve` owns one task that reads the effective mode **every 1 s and on SIGHUP**, with its
  **own read-only connection** (never the shared writer lock, so a stalled writer cannot stall the mode; ADR 0009 section 7 solves the same problem for revocation), cheap-checking `PRAGMA data_version` first, and publishes the value on a `tokio::sync::watch`
  channel that the connector and the accept loop read. It publishes **`min(stored, ceiling)`**, never the stored value unclamped. Every read has a **per-read deadline of 1 s**; a read that hangs counts as failed (a hang cannot hold the last good mode). **Fail closed:** after three consecutive failed reads (3 s) it publishes `privacy` and logs it, and a corrupt row (above) is a failed read at once. The corrupt-row rule and this rule agree: no read ever yields a mode it did not validate, and "publishes `privacy`" is the failure result; a later successful read publishes the stored value again (the operator's last decision).
  The restore is automatic, logged as one line, and the audit table does not record it, because nobody changed the mode (the Q8 ruling covers only the automatic return; the log line and the absence of an audit row are this ADR's design).

### 6. Config gating

**Rule.** Config load validates the configuration against the effective mode (`Config::check_mode(effective)`). Every key the parser accepts is in **exactly one** of two lists in core: `MODE_GATED_KEYS` (key, needed
mode) or `NO_EGRESS_KEYS` (the key cannot make a connection or widen who may connect). A test enumerates the keys the parser accepts and fails if one is in neither or in both, so **a new key cannot skip the decision** (SEC-10).
A gated key at its **off value** (false, absent, empty list) is accepted in every mode; at any other value it is **refused, never ignored and never silently enabled**.

**Refusal message** (typed error `NeedsMode { key, needed, current }`, exit 2, no value echoed, ERR-5, ERR-6, SEC-6):

```
config: backup.target needs mode backup (current: privacy)
```

It names the key and the mode needed, nothing else: the value could be a host. Raising the mode is the operator's step (`wardenlens mode set backup` after `mode.max`, section 5), so a configuration must be written in the order *ceiling, mode, key*; `config check` reports
every offending key at once.

**Initial table.** Keys that exist today are all `NO_EGRESS` or class-checked at load; the rows for features not built yet are the contract their tickets must satisfy.

| Key (section) | List | Needed mode | Note |
|---|---|---|---|
| `[mode] max` | no-egress | n/a | the ceiling itself |
| `api.*` (`listen`, `allow_unspecified_bind`, **`allow_cgnat_bind`**, `tls_*`, `allowed_origins`, `hsts_max_age_secs`, `trusted_proxies`, `event_ws_*`, `max_downloads*`, `max_transfer_secs`) | no-egress | n/a | bind classes, TLS and admission are separate layers (section 3); a public bind is refused below `full` by ADR 0015 (#375) |
| `auth.*`, `ui.*`, `service.environment`, `live.*`, `clip.*`, `recap.*`, `storage.*`, `recording.*`, `database.path`, `secrets.key_file` | no-egress | n/a | local only |
| `restream.upstream` and `restream.direct` (ADR 0013) | gated | `privacy` | class `Loopback`, `Private` or `UniqueLocal`, IP literal, enforced at load in every mode; **link-local is refused at load (amends ADR 0013, row E5 notes)** |
| `cameras.*` (ADR 0012 section 11) | no-egress | n/a | `lent`, `allow_changes` and the TTLs act on LAN cameras; a vendor account route is gated by route (ADR 0012 8.2) |
| vendor accounts and grants (ADR 0012 sections 7, 8, 10; routes, not file keys) | gated | `full` | `409 mode_forbids` |
| `webrtc.ice_servers` (#341) | gated per entry | `privacy` for `Loopback`, LAN, TAILNET addresses; `full` for a public one | by the class of an IP literal; a name is judged at connect time by the connector |
| `ai.<feature>.cloud` (epic #25) | gated | `agents` | opt-in (owner ruling 2026-12-12); per-feature, naming the payload class, none by default (design) |
| `backup.*` (backup feature) | gated | `backup` | any non-off value |
| `notify.*`, `update.check` | gated | `full` | any non-off value |
| `api.allow_public_bind` (ADR 0015) | gated | `full` | any value other than false; a wildcard covering a public address also needs `api.allow_unspecified_bind` |
| `remote.access`, `remote.proxy_listen`, `remote.allow_unprivileged_proxy_port`, `remote.tailscaled_socket` (ADR 0015 section 6) | no-egress | n/a | `tailscaled` is a separate process (E15); the socket is local IPC; all four are in `NO_EGRESS_KEYS`, and the key-list test names all four |

### 7. Exposure

- **Health.** `GET /api/v1/health` (public) gains `"mode":"privacy|agents|backup|full"` (owner ruling 5, amends ADR 0004 section 9): `{"status":"ok","ui":"served","mode":"privacy"}`. It remains free of
  version, user, session and host data (ADR 0009 section 6.5). The disclosure to an unauthenticated peer is the owner's ruling; the ceiling and the history are **not** in health.
- **`wardenlens status`** prints the effective mode, the ceiling, the time and actor kind of the last change, the keys that exceed the mode, and per-camera `denied_by_mode`. It also works against a stopped service (it reads the index).
- **`GET /api/v1/mode`** (authenticated, any role): the effective mode, the ceiling, the last change time and actor kind, and the list of "purpose (class)" pairs disabled relative to `full`. `PUT` is section 5. Both are routes in the ADR 0009 route-table
  loop test (a viewer is `403` on `PUT`, unauthenticated is `401`).
- **Session bootstrap.** ADR 0009 section 6.4 reserved the key `mode`; this ADR takes it, so the UI shows the badge from the bootstrap body without a second call.
- **UI.** A badge in the shell on every page (like the `environment` badge), a Settings section with the mode, ceiling and recent history, an admin form where the operator types the mode name, and a **downgrade preview that lists exactly what the API
  says it disables, as "purpose (class)"**. Below `full` the vendor-account section is disabled with "needs mode full". UI hiding is cosmetic; the server enforces.

### 8. Agent tooling

**Decision.** Agent tooling (the `scripts/*`, the hooks and the agent briefs) learns the mode, and refuses live deployment data below `agents`, as follows.

- **How it learns.** `scripts/lib/mode.sh` function `deployment_mode` runs the **absolute, owner-installed binary `/usr/local/bin/wardenlens`** (never a path under `$HOME`, which is an environment override, and never `cargo install` output) with `mode show --format json` against the **fixed deployment-config path**
  `/etc/wardenlens/wardenlens.toml` (the product's own default, ADR 0006 and `docs/config.example.toml`; a staging deployment has its own fixed path, and its mode is its own). **It refuses to execute the binary unless it and every parent directory are owned by root and not writable by the calling uid** (checked with `stat` **without following links**; **a symlink anywhere on the path is refused**); otherwise it counts as `privacy`. The call is `/usr/bin/env -i /usr/local/bin/wardenlens --config /etc/wardenlens/wardenlens.toml mode show --format json`: **an empty environment** (no `HOME`, `XDG_*`, `WARDENLENS_*`, `LD_PRELOAD` or `PATH`, so the binary reads no override and the one `--config` argument is the fixed path), with **absolute paths for `stat`, `timeout` and `jq`**, and **the same root-owned check applies to `/etc/wardenlens/wardenlens.toml` and its parents**, because its `database.path` picks the index the mode is read from. A binary built from
  the working tree is never used (the hooks of ADR 0006 section 9 follow the same rule). `mode show` prints **`min(stored, file ceiling)`** (the index is not root-checked, so the stored value is clamped by the root-checked file's `[mode] max`) as exactly `{"mode":"<privacy|agents|backup|full>"}`: one key and no other; the script parses against that schema.
- **Fail closed to `privacy`.** A missing or untrusted binary (the check above), a missing or unreadable config, a non-JSON output, an unknown mode name, an extra or missing key, a timeout (5 s) and a non-zero exit **each count as `privacy`**, and the message
  says which.
- **What counts as live deployment data.** Recordings (the storage roots), the index (`database.path`), the vault and its key, the deployment config file, the service logs (`docker logs`), `docker exec` into the deployment's containers, and
  any response of the deployment's own API (health included). Paths come from the deployment's config, never from literals in the repository (ARCH-7). **Not** deployment data: the repository, tickets, CI, synthetic fixtures, the camera catalogue.
- **`scripts/ops` is the only sanctioned path.** Read-only subcommands `status`, `health` and `logs` (bounded by lines and time). Below `agents` it exits 3 with "deployment is in privacy mode". From `agents` up it pipes every output through
  `wardenlens vault redact` (ADR 0006) and **fails closed when redact cannot run**. `scripts/agents` refuses the role `ops` below `agents`.
- **Hooks (owner installs; locked paths).** The guard refuses a command that reads the paths above unless it is `scripts/ops`, and a PreToolUse hook for Read, Grep and Glob refuses them when `deployment_mode` is below `agents`. Both are drafted
  in the scratchpad by the implementing ticket (#364) and installed by the owner after a full `diff -u` review (SEC-11 privilege change). **Agents never edit `.claude/hooks/**`, `.claude/settings*.json`, `.githooks/**` or `.github/workflows/**`.**
- **Honest limit.** What redaction removes is the **vault's values** (hosts, credentials, names, serials, MACs of ADR 0006). It does not remove event times, counts, camera ids or anything the vault does not hold; `scripts/ops` therefore shows
  *operational* data by design and is not a privacy filter for recordings, which no `scripts/ops` subcommand reads. This is best effort in the sense of ADR 0001: the guard cannot see interpreter strings, aliases and the other listed gaps, and an agent
  that holds a shell as the operator can also run `wardenlens mode set` or edit the host file. The mode is a safety net against an agent's mistake, not a boundary against a hostile agent on the host. A deployment that needs that boundary runs
  agents on another host (Consequences).

### 9. Provenance policy

**Problem.** `scripts/verify check` proves three Opus verdicts on a SHA. It does not prove **who wrote the code**: the implementer's commits carry whatever trailer anything put there.

#### 9.1 What is, and is not, evidence

- **Commit trailers (`Co-Authored-By`, model names, "Generated with ...") are self-declared and are never sufficient.** They are not checked as proof; they are only compared with the ledger, and a disagreement is reported.
- **The ledger is declared by the controller.** Hash chaining and a published head make a *later edit* of it evident. They do **not** stop a dishonest controller at record time: if the controller writes a row claiming a model that did not run, the chain
  faithfully records the lie. The ledger turns an unaccountable claim into a durable, checkable one; it does not attest the model.
- **The launch call can override the model (residual risk 11).** The `model:` frontmatter is what the ledger records, but the controller's launch call may name another model; nothing here sees that. The ledger is a declaration (above), and the exact id it records is the one the controller states.
- **The real boundary is the token.** Only the operator's `gh` token, kept on the frontier-controller host, can post a trusted status (`scripts/verify` already ignores a `verify/*` status whose creator is not `gh api user` or is a bot). **A future local-model host must not hold that
  token, and must not hold write access to the ledger.** If it does, the boundary is gone.

#### 9.2 Roles and tiers (owner ruling 2026-11-29 (2))

| Ledger role | Counts as | Minimum tier | Notes |
|---|---|---|---|
| `implementer` | **author** | `medium` | writes code |
| `controller` | **author** (its own commits: merges of `main`, carried tests) and planning | `large` | |
| `planner` | planning | `large` | records a row; produces no commit |
| `reviewer`, `security-auditor`, `adversary` | **verifier** | `large` | one verdict dimension each |
| `owner` | **exempt author** (9.4) | none | the trusted human |
| `assist` | **assistant** | none | local-model agents; **never an author and never a verifier**; commits an assistant produced are not attributed by an `assist` row |

Tiers are `medium` < `large` < `huge` and vendor-neutral (any vendor's model may be listed). A model is in the allow-list or it is not; **"frontier" in the owner's rule is exactly "listed"**, and the criterion for a listing is that the owner accepts the model as **frontier-class** (owner ruling 2026-12-12: Opus-level models from OpenAI, Google and others). A local
model is simply not listed (and a listing does not prove locality either way; 9.1).

#### 9.3 The allow-list

- **Content and format.** One strict JSON file, no comments, parsed by `jq` with an exact schema, listing several vendors side by side:
  `{"version":1, "role_min_tier":{role: tier,...}, "models":[{"vendor":"...","id":"...","tier":"...","roles":[role,...]},...], "aliases":{alias:id,...}, "owner":{"github_login":"..."}}`.
  A model may act only in a role listed in its own `roles` **and** whose minimum tier (`role_min_tier`) its tier meets: both must hold. Vendor and role names are of the charset `[a-z0-9-]{1,32}`, model ids of `[A-Za-z0-9._:/-]{1,64}`. An unknown key, a duplicate id, an unknown role or tier, or a bad charset **fails the parse**, and a failed parse fails the gate (no fallback).
  The role minimums live **in the file**, so a code change cannot lower them. **The per-model `roles` field is this ADR's design, derived from `CLAUDE.md`'s "Sonnet implements, Opus verifies"; the 2026-11-29 ruling (2) is tier-only** (a `large` model meets the implementer minimum of `medium`, and `roles` is what stops it being the implementer). The three entries the owner ruled on 2026-12-12 (the tiers follow ruling 2026-11-29 (2): Fable is `huge`, Opus `large`, Sonnet `medium`):
  `{"vendor":"anthropic","id":"claude-opus-5-5","tier":"large","roles":["controller","planner","reviewer","security-auditor","adversary"]}`,
  `{"vendor":"anthropic","id":"claude-fable-5-2","tier":"huge","roles":["controller","planner","reviewer","security-auditor","adversary","implementer"]}`,
  `{"vendor":"anthropic","id":"claude-sonnet-5-5","tier":"medium","roles":["implementer"]}`.
  Opus-level frontier models of other vendors are added **by the owner at install (#366)** with their own `vendor` and exact `id`; this ADR does not guess their ids. **Aliases.** `.claude/agents/*.md` frontmatter holds aliases (`model: opus`), not ids, so the file carries an explicit map `"aliases":{"opus":"claude-opus-5-5","sonnet":"claude-sonnet-5-5"}` (an alias must resolve to a listed id; an unknown alias, or one that maps to an unlisted id, is refused). The map is part of the owner-locked file, so the allow-list still names exact ids, and **the ledger records the exact resolved id**, never the alias. The harness can still override the model at the launch call: see 9.1.

- **Locked, human-only location: `.claude/hooks/provenance/allowlist.json`.** Chosen over the alternatives because it needs **no new lock**: `Edit` and `Write` on `.claude/hooks/**` are denied in `.claude/settings.json`, and the Bash guard's tamper rule already
  covers `.claude/hooks`. It also **cannot break the shellcheck globs**: `scripts/gate` and `ci.yml` check `.claude/hooks/*.sh` (a `.json` file in a subdirectory matches nothing) and `.githooks/*` (untouched). A file under `.githooks/` would match `.githooks/*`
  and break shellcheck, and a new top-level directory would need three new locks. A test asserts that no shellcheck glob in `scripts/gate` or `ci.yml` can match the file (it fails if a glob is widened to `.claude/hooks/**`).
- **Read by the gate from `origin/main`, never from the PR tree** (the fetch is hardened in 9.6): `git show origin/main:.claude/hooks/provenance/allowlist.json` after the verified fetch. A PR that edits the list is judged by `main`'s list, so it cannot widen its own authority; the change takes effect when it merges.
- **SEC-11 staged pin.** Until the owner installs it, the file is staged as `scripts/hooks-staged/provenance-allowlist.json` and pinned by **exact sha256 of both sides** in `scripts/hooks-staged/REVIEWED_DIFF`, or byte-identical to the installed one, by the existing rule. The pairing code
  (`scripts/tests/lib/hook-pairing.sh`) maps a staged name to `.githooks/<name>`; it gains one table entry mapping `provenance-allowlist.json` to `.claude/hooks/provenance/allowlist.json`. That change is itself in the enforcement set (9.8).
- **Changing the list is a privilege change**: a full `diff -u` review, and the PR is merged by the owner (owner ruling 2026-12-12).

#### 9.4 The ledger and owner-authored commits

- **Ledger.** An append-only, hash-chained file `ledger.tsv` (mode 0600) in the agent state directory outside the repository, next to `inflight.tsv` (`scripts/agents`, #365). Each row: sequence number, UTC time, kind (`record`, `done`, `fail`, `commit`,
  `owner`, `assist`, `override`, `merge`), role, model, REF (`#N` or a PR number), input SHA, produced SHAs, and `prev`, the sha256 of the previous row's bytes; a row's own hash is the sha256 of its bytes. The model for a subagent comes from the `model:` frontmatter of
  `.claude/agents/<role>.md` **read with `git show origin/main:`, never from a worktree** (a PR cannot change the model it will be judged as); the alias is resolved through the allow-list map (9.3) and **the exact id is recorded**; for the controller it is an explicit value in the strict charset. `scripts/agents ledger verify` recomputes the chain and
  names the first bad row; `ledger head` prints the head hash. Concurrent appends take the existing `flock`.
- **Publishing the head.** Every `verify/provenance` status (and a PR comment) carries the ledger head hash (first 12 hex digits, the rest in the comment). GitHub's record of those heads is outside the ledger file: a verifier checks that each previously published head is still an
  ancestor in the current chain, so a rewritten or truncated history is **evident** (not impossible).
- **Owner-authored commits (owner decision 2026-12-12).** The owner's words, from the comment on #345 of 2026-12-12 19:35: *"owner-authored commits are exempt and recorded. The owner's own commits are allowed under ledger role `owner` and get `verify/provenance` without agent verification."* This ADR neither widens nor narrows them. **The owner is trusted** (they hold the repository, the token, the deployment and every lock; no mechanism here constrains them), and every owner commit is still recorded.
  **What the words settle, and what they do not.** They settle that an owner commit gets `verify/provenance` **without a reviewer, security-auditor or adversary run and without author rows**. They do **not** say that the three statuses `verify/quality`, `verify/security` and `verify/adversarial` (ADR 0001, `scripts/verify check`) are waived. The words do not settle it, so **this ADR, failing closed, still requires all three on an owner PR**; the owner posts them with the existing `scripts/verify mark` (a design decision, not an owner ruling). If the owner means to waive them, that is a new ruling and an amendment to this paragraph.
- **An owner row is never inferred (design decision).** The `owner` row is written by `scripts/agents owner-record`, which takes **no positional arguments**: it asks for the PR number and **every commit SHA of the PR**, which the owner types on `/dev/tty` (no flag, environment variable or stdin), checks the conditions below against GitHub, and only then appends the row. **A "row of a commit" means a row whose produced SHAs list that commit.** Verifier `done` and `fail` rows carry the PR number and head SHA as **input only**, so they never count (an owner PR can therefore have verifier rows, 9.5.4). A commit that is a produced SHA of **any** non-owner row (author, `assist`, `override`) never takes the owner path, so an `assist`-only commit stays unattributed and refused; a commit with **no** row is **refused as unrecorded** (it is not "vacuously the owner's": the shared account makes every agent PR meet conditions 1 to 3, so the absence of a row proves nothing). **Merge commits:** the controller writes a `merge` row for **every** routine merge of main into a PR branch, an agent PR's as well as an owner PR's (`git merge origin/main` puts main as the **second** parent). A `merge` row qualifies when its commit has **exactly two parents, one an ancestor of the verified main commit (9.6) and the other in the PR's own range (`merge-base..HEAD`) with rows of its own**, and `git merge-tree --write-tree <p1> <p2>` reproduces the commit's tree exactly. **Several merge bases make `merge-tree` ambiguous: refuse** (the owner can redo the merge). A merge commit whose only row is a qualifying `merge` row needs no author row and does not disqualify the owner path; any other controller row does. The ledger test `ledger_merge_row_branch_first_main_second` uses the real parent shape of this PR's merge 860fd38 (branch first, main second), with the swapped shape, a third parent and several merge bases as refused or accepted cases.
- **An owner row is not proof against a local process (design decision, stated plainly).** Any process running as the operator's uid can write an owner row: by appending to `ledger.tsv` (mode 0600, the same uid; the chain is a plain sha256 that any writer can recompute) or by driving `owner-record` through a pseudo-terminal (`script -qec`), and a guard that matches the subcommand name cannot see a name built at run time. The TTY is a convenience against accident, not a boundary. **What the owner path rests on is the GitHub conditions below and the three `verify/*` statuses, which an owner PR still needs; under the shared account conditions 1 to 3 hold for every agent PR and the statuses can be forged from the same uid, so this is a speed bump, not a boundary** (with verifier `done` rows under 9.5.4). **Downstream owner actions** (the Owner-action row of the downstream table, not made here): a guard rule and a `settings.json` deny for writes to `ledger.tsv` other than through `scripts/agents`, and refusal of `owner-record` for agents; and, **optionally and at the owner's choice, not decided here**, a hardware-touch signing key (`ssh-keygen -Y sign` with an `-sk` key, its public key in the allow-list), after which the check would verify a signature on the owner row.
- **How an owner commit is recognised (owner ruling 2026-12-12: the GitHub account).** The allow-list holds `owner.github_login`. `owner-record` (at record time) and `scripts/verify provenance check` (at every check, from the **recorded** SHAs) ask the GitHub API with the operator's `gh` token and require **all** of:
  1. the PR's `user.login` (the account that opened it, authenticated by GitHub) equals `owner.github_login`;
  2. for every commit of the PR (`GET repos/{owner}/{repo}/pulls/{n}/commits`, which lists author and committer **logins** as GitHub resolved them): `author.login` equals the owner login, and `committer.login` is the owner login or `web-flow`. **The API returns at most 250 commits, so the list length is compared with the PR's own `commits` count and any mismatch is a refusal**;
  3. for a commit whose committer is `web-flow` (made in the web UI or by a merge or update-branch button), `commit.verification.verified` is `true` (GitHub signs those; no other signature is read);
  4. **no ledger row other than an `owner` row, or the controller `merge` row of the merge-commit rule above, lists any commit of the PR in its produced SHAs** (checked at record time and at every check).
  Anything else is not an owner PR: its commits need author rows (9.5). A commit pushed straight to a branch with no PR cannot be an owner commit here (the check runs on PRs).
- **What the GitHub check trusts, and what it cannot show.** It trusts **GitHub** (that the login on a PR and a `web-flow` signature are real) and **the operator's token** (the API answers come through it). `author.login` is derived from the commit's author **email**, which git lets anyone set, so conditions 2 and 3 alone prove little; the authenticated facts are the PR opener (1) and the `web-flow` signature (3). **If the controller's agents push with the owner's own account or token, GitHub cannot tell the owner from an agent: an agent PR would satisfy 1 and 2.** The ledger and the guard are then the only separation, the ledger is the controller's declaration (9.1), and neither stops a process running as the operator (above). A separate machine account for the controller's pushes would restore that distinction; **the owner considered it and declined it on 2026-12-12** (owner comment on #345, 2026-12-12 20:41), so the controller host keeps using the owner's account and token. With that ruling, **GitHub cannot tell the owner from an agent**, and conditions 1 to 3 hold for every agent PR, while the `verify/*` statuses can be forged from the same uid (residual risk 10).
- **Offline.** The API check cannot be made without the network. In `scripts/gate` an offline run reports `provenance: owner commits unverified (offline)` and **passes with that warning** (with `WARDENLENS_REQUIRE_LEDGER=1` on the controller host it fails, exactly like a missing ledger); agent-authored commits are still fully checked offline from the ledger. In `scripts/verify check`, which needs `gh` anyway, an API failure is a **refusal**. Nothing is cached: a cached answer would outlive a changed PR. This keeps the ruling "no CI-only checks": the check runs locally with the operator's token, and the status it posts is a mirror.
- **Local-model assistance.** An assisting local model gets an `assist` row (model, REF, what it touched). Its row never attributes a commit. The change reaches `main` only as a commit **authored by an allow-listed frontier author role that reviewed and committed it**, recorded as such; a commit whose only row is `assist` is
  unattributed and refused. The tooling cannot tell whether the frontier author really reviewed the assistant's work (9.1); it can only make the declaration explicit and durable.

#### 9.5 What the check requires

`scripts/verify provenance check` (offline; reads the ledger and the temporary repository of 9.6, and takes the **verified main SHA and the PR head SHA as arguments**, so it never resolves a local `origin/main` or `HEAD`) passes iff:

1. the allow-list parses (9.3) and the ledger chain verifies;
2. **every commit** in `merge-base(MAIN, HEAD)..HEAD` (MAIN and HEAD are those two arguments), merge commits included, is the produced SHA of at least one ledger row whose role is an author role, or of an `owner` row (9.4: it is written by `owner-record`, and the check cannot tell who wrote it) **and of no other row except the controller `merge` row of 9.4** (a commit with no row, or with `assist` rows only, is refused); **for an author row**, its REF is the PR's ticket, its model is in the allow-list and its tier is at least the role's minimum (these conditions do not apply to `owner` or `merge` rows; a `merge` row is judged by the rule of 9.4);
3. the diff does not touch the enforcement set (9.8), or, if it does, it is reported as `PRIVILEGE CHANGE` and `verify check` refuses to *auto-merge* it (the owner merges, owner ruling 2026-12-12);
4. for a PR, the verifier verdicts (`verify mark`, #368; **an owner PR needs the three `verify/*` statuses too, with verifier `done` rows whose input SHA is the head, 9.4**) were accepted only with a `done` row of a verifier role, a model of at least `large`, the PR number and the SHA. A `fail` verdict is accepted with no row (fail-safe), and an owner override at the round cap
   (ADR 0001, `docs/WORKFLOW.md`) is a visible `override` row that names the owner's comment.

A SHA is the commit as pushed: a later amend or rebase changes it, the new SHA has no row, and the check refuses it until it is recorded (so the record is made after the history is final).

#### 9.6 Where it runs: locally first (owner ruling 2026-12-12)

There is **no CI-only check**. The one implementation, `scripts/verify provenance check`, is run:

- **in `scripts/gate`, every time.** What it does depends on what the host holds, and it says which: with a ledger it runs the whole of 9.5 over `origin/main..HEAD` and **fails** on any gap; **without a ledger** (a contributor's clone, CI) it still parses and checks the allow-list from `origin/main`, runs its own
  tooling tests, and prints `provenance: no ledger on this host, unproven` and **passes with that warning**. On the controller host `WARDENLENS_REQUIRE_LEDGER=1` (set in its profile, like `WARDENLENS_REQUIRE_VAULT` for the vault scan) turns that warning into a failure, so the controller cannot run an unproven gate by mistake.
- **in `scripts/verify check`**, which is the merge authority, and which refuses any PR whose head has no `verify/provenance` status. Here "no ledger" is a **refusal**, not a warning.
- **in CI as a mirror**: CI runs what `scripts/gate` runs, so it gets the warning, and **no merge decision depends on it**.

The status `verify/provenance` is posted by `scripts/verify provenance mark PR` only after the check passed on that exact head SHA, in the format the trust rule of `scripts/verify` already requires (creator is the operator, not a bot, description starts with
`Opus provenance verification`, then the head hash). It is a **mirror of a local result** exactly as the existing `verify/*` statuses are, never an independent check. (CI today runs its own shellcheck and tooling-test lines rather than `scripts/gate` itself, so they have drifted;
making CI call `scripts/gate` is a follow-up.)

**Which code runs the check (design decision).** `provenance mark` and `verify check` are **authoritative only when started through the launcher `/usr/local/libexec/wardenlens/verify-entry`**, a **root-owned install outside every repository checkout**, which the owner installs from a reviewed main commit (an Owner-action). It and every parent directory must be root-owned and not writable by the calling uid, checked as in section 8 (`stat` without following links; a symlink anywhere on the path is refused). **A launcher started from any repository path, the main checkout and every worktree included, is never authoritative** (a PR can carry a copy that skips the fetch): it says so and its result is never posted. The installed launcher (a) holds the repository `owner/name` as a **constant**, exports `GH_REPO=<constant>`, and every `gh` call in it and in the code it runs uses `-R <constant>` (so the repository resolution of `scripts/verify` from git remotes cannot be steered); (b) fetches `main` with an explicit URL built from the constant and an explicit refspec, ignoring `remote.origin.url` and `remote.origin.fetch`; (c) compares the fetched commit with `gh api repos/<constant>/commits/main` (`sha`); (d) **exports that commit without trusting any configuration**: git runs with `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, `--no-replace-objects` and `-c core.attributesFile=/dev/null`, and the tree is written with `git ls-tree` and `git cat-file` (never `git archive`: a filter or an attribute could forge its output while the SHA comparison still passes) into a temporary directory; it then runs **that export's** `scripts/verify` and `scripts/agents ledger verify`. So the check code, the enforcement-set list and the ledger verification are main's, never the PR's. A mismatch, a failed fetch or API call, or being offline is a refusal. **`verify check` re-runs the whole of 9.5 itself and never relies on a posted `verify/provenance` status alone** (the trust rule of `scripts/verify` checks only the creator and the description prefix). A PR that edits these files is judged by the old ones and takes effect when the owner merges it, and the installed launcher is replaced only by the owner. `scripts/gate` runs the tree's own copy, a convenience that proves nothing for a merge, and keeps its warn-or-fail rule. **Requiring this exact absolute path before `gh pr merge` is a guard rule, a hook change and so a downstream owner action** (Owner-action row); until it is installed the requirement is a convention of `docs/WORKFLOW.md` that nothing enforces.

#### 9.7 Branch protection, and the public contributor

- **Branch protection is a mirror and is not available on this plan (ADR 0001, owner decision 2026-11-22: tooling-only enforcement).** The epic's "require `verify/provenance` in branch protection" (#370) is therefore reconciled as: *if* the plan ever allows required status contexts, the owner adds
  `verify/provenance` next to the three `verify/*` contexts and CI. Until then **`scripts/verify check` and the gate are the enforcement**, and #370 stays blocked and is not an acceptance criterion of the provenance work.
- **A public contributor's pull request.** A contributor has no ledger rows and cannot have any (the ledger is on the controller host, outside the repository). Such a PR is **not merged as it stands**: `scripts/verify check` refuses it (its commits are unattributed). The contributor can run `scripts/gate` locally and
  sees the `no ledger on this host, unproven` warning, which the contributor's guide explains. The maintainer treats the PR as a proposal in one of two ways: (a) the owner reviews it and **adopts** it as the owner's own commits (the owner **re-authors** the contributor's commits as their own, because commits that keep the contributor as author fail condition 2 of 9.4; role `owner`, recorded; the contributor is credited in the message, which proves nothing), or (b) the ticket is
  implemented again by an allow-listed frontier agent through the normal workflow, using the PR as a reference. Neither path lets a contributor's commit reach `main` unrecorded.

#### 9.8 The SEC-11 enforcement set, extended

SEC-11's set (the pinned files, the pin file, the code that checks them) gains, as **privilege-change files** that need a full `diff -u` review and, for a PR, the owner's merge:

1. `.claude/hooks/provenance/allowlist.json` and its staged copy `scripts/hooks-staged/provenance-allowlist.json`;
2. its pin line in `scripts/hooks-staged/REVIEWED_DIFF`;
3. the provenance check code: **all of `scripts/verify`** (not only its `provenance` subcommand: the trust rule and `check` decide the merge), the `owner-record` subcommand of `scripts/agents`, the ledger functions of `scripts/agents` (and any `scripts/lib/` file they source), the mapping table in `scripts/tests/lib/hook-pairing.sh`, and the tests `scripts/tests/verify.test.sh` and `scripts/tests/agents.test.sh`;
4. the `scripts/gate` line that runs the provenance step and the tooling-test loop that covers it;
5. `scripts/lib/mode.sh`, the owner-installed binary path `/usr/local/bin/wardenlens` it executes and the fixed environment and config path of its call (section 8);
6. the launcher source in the repository and its installed copy `/usr/local/libexec/wardenlens/verify-entry` (9.6).

A new shell file in the set must be added to the shellcheck lists of `scripts/gate` **and** of `ci.yml` (which only the owner edits). The text of SEC-11 in `docs/CODING_GUIDELINES.md` is updated by #369.

## Decision

1. **Modes:** `privacy` < `agents` < `backup` < `full`, default `privacy`, one `Ord` enum; the table of section 1; anything not named needs `full`.
2. **One inventory table (2.2)**, E1 to E16, over the one classifier of 2.1 (ADR 0015's class names; `LinkLocal` refused as a peer and as an egress target); `EgressPurpose` has one variant per purpose of E1 to E12 and E16; a class absent from a purpose's rows is denied in every mode.
3. **Inbound:** the accept loop admits by four inputs, source class, listener class, arrival and local-address class, plus the last funnel reading in table A (section 3, ADR 0015 tables A, S and L and rule F): loopback and LAN sources in every mode, a tailnet peer by arrival on the proxy listener (or on a tailnet-bound listener) in every mode, public only in `full`, `LinkLocal`, `Unspecified` and `Refused` never; ADR 0015 is authoritative for the tailnet rows; `api.allow_cgnat_bind` stays an ungated bind opt-in.
4. **Choke point:** pure `mode` module and `Connector` port in core; adapter crate `wardenlens-egress` (core only; only `cli` depends on it); decide before DNS, resolve once, refuse if any answer fails (or more than 16 answers), connect only to a vetted address, never re-resolve,
   log without hosts; the `clippy.toml` list of 4.7 (including process spawns, retina entry points and the `SocketAddr`-typed bind rule); retina dialled by an approved IP-literal lease (revoked by (purpose, class) on a lowering, E2 and E7 included); UDP discovery through `Connector::datagram`; four proof layers including a `strace` audit.
5. **Mode storage:** option A (config ceiling plus index-held effective mode), typed confirmation, append-only audit, atomic change, downgrade applied within one watch tick with the disabled list, live connections closed by (purpose, class), 1 s plus SIGHUP watch, fail closed to `privacy`.
6. **Config gating:** `MODE_GATED_KEYS` or `NO_EGRESS_KEYS`, exactly one; refusal `config: <key> needs mode <needed> (current: <current>)`.
7. **Exposure:** health `mode`, `wardenlens status`, `GET` and `PUT /api/v1/mode`, the bootstrap key `mode`, the UI badge and Settings section.
8. **Agent tooling:** the root-owned `/usr/local/bin/wardenlens` (refused unless it and its parents are root-owned and not caller-writable) and fixed config path, fail closed to `privacy`, `scripts/ops` the only path, redaction via `vault redact` from `agents`, mode governs deployments (not the public repository).
9. **Provenance:** tiered allow-list at `.claude/hooks/provenance/allowlist.json` read from `origin/main`, hash-chained ledger with published head, `verify/provenance`, owner-authored commits exempt and recorded (decision 2026-12-12; an `owner` row only by the explicit `owner-record` act, never inferred; the three `verify/*` statuses still required), the check code taken from `origin/main` and run in `scripts/gate` and `scripts/verify check`
   (no CI-only check), local models `assist` only.

## Downstream tickets

What changes for each ticket this ADR amends. #317, #318, #319, #322, #323 and #324 were read from their issue bodies on 2026-12-12 and all list #345 as a blocker.

| Ticket | What changes |
|---|---|
| #317 (Baichuan session and motion source) | The TCP session to the camera is purpose `camera` (E1, or E2 for a public address): the source takes `C: Connector`, and **every reconnect** (core `Backoff`) is a new request, so a lowered mode or a changed answer is honoured. A denial is a typed `Denied` kind, **not** the Auth kind, and does not retry at the degraded rate. Test: a denying fake connector gives zero dials. |
| #318 (Dahua digest long-poll) | The "existing hyper client" must not use `hyper_util`'s `HttpConnector` (a banned type, 4.7): it uses `hyper::client::conn::http1` over a stream from the connector, as `onvif` does. Purpose `camera`; no redirect is followed (each hop is a new request). Same reconnect and `Denied` rules as #317. |
| #319 (`wardenlens-tapo` client) | The HTTPS local API is to the camera itself: purpose `camera`, TLS through `wardenlens-tls` (ADR 0012). The cloud credentials are only the password the camera checks, so **no call to a vendor cloud** is made (ADR 0012 8.4); a future call to one would be E8 and `full`. The crate takes `C: Connector` and does not name `rustls`. |
| #322 (camera change routes and vendor-account route) | `PUT /api/v1/vendor-accounts/...` and the grant routes answer `409 {"error":"mode_forbids"}` below `full`; `GET` and `DELETE` work in every mode. A change route whose driver needs a vendor account (Tapo) is refused below `full` for propose, apply and revert (ADR 0012 9.1 rule 5a); other change routes are unaffected by the mode. The two mode routes (`GET` and `PUT /api/v1/mode`) are separate rows of the same route table loop test. |
| #323 (Reolink HTTP enable) | Purpose `camera` (E1); the mode does not change it. The test that the fake server records zero writes when the journal refuses is joined by one that a denying connector gives zero writes too. |
| #324 (wire drivers into `serve`) | Builds the one `TokioConnector`, seeded and updated from the mode watch of section 5, and gives it to every source and configurator. The driver registry does not start a vendor-account driver unless the mode is `full` (health `vendor_accounts: "disabled_by_mode"`, camera `degraded: vendor_account_unavailable`). Config is checked against the effective mode before any bind or dial (#357). The vendor-account PUT is the route of #322 and obeys its refusal. |
| #327 | The vendor-accounts Settings section is disabled below `full` with "needs mode full"; its routes answer `409 {"error":"mode_forbids"}` (ADR 0012 section 8.2, confirmed); `DELETE` and `GET` work in every mode. |
| owner action | Changes agents cannot make, drafted in the scratchpad and installed by the owner after a full `diff -u` review (SEC-11): (1) the guard rule refusing `scripts/agents owner-record` for agents, and a guard rule plus a `settings.json` deny for writes to `ledger.tsv` other than through `scripts/agents` (9.4); (2) the launcher, installed root-owned at `/usr/local/libexec/wardenlens/verify-entry` from a reviewed main commit, and the guard rule naming that absolute path before `gh pr merge` (9.6); (3) the guard and Read/Grep hooks of section 8; (4) the `hook-pairing.sh` mapping entry of 9.3; (5) on a Docker deployment, a host binary at `/usr/local/bin/wardenlens`, root-owned and able to read the index (otherwise tooling reports `privacy`, section 8); (6) **optional, the owner's choice, not decided here:** a hardware-touch signing key (`ssh-keygen -Y sign` with an `-sk` key, public key in the allow-list), after which the check verifies the signature on the owner row. |
| #358 | Also: the inbound lowering tests of section 3, including the row for an undeterminable forwarded client (in `full`, a proxied WebSocket, then a lowering to `privacy`, and it is aborted) and the accept-versus-sweep race. |
| #353 | Also: rows E4 and E4b per bind class (E4b: `Public`, `full` only), including a health probe to a link-local listen address, which is refused before any dial with the reason `health_unreachable_link_local` (a test asserts zero connects). |
| #352 | Also: the `ApprovedAddr` lease and revocation handle (4.4), the retina entry-point list and the one `ingest` URL function (4.6), the `third_party/retina-0.4.22.patch` line making `Host::Domain` an error (named here, **not made here**), the process-spawn bans and the bind helper (4.7); `TeardownPolicy::Never` and the `control()` authority finding `foreign_base_url` (4.4), a patch line in `RtspConnection::connect` refusing any target but the approved `SocketAddr`, and the pin test of callers and spawns (4.6). **Test:** a fake camera answers DESCRIBE with a foreign `Content-Base` and, in a second run, a foreign `Content-Location` (another port); after a drop and after a revocation the fake at that port sees zero accepts (seeded from the round-3 probe `retina-teardown`, which has `POLICY` and `HDR` switches), and ingest logs `foreign_base_url` and keeps the session. |
| #328 | Row E5: purpose `restream_upstream`, `privacy`, `Loopback`, `Private` and `UniqueLocal` only, TAILNET and link-local excluded (this ADR amends ADR 0013's validation), IP literal. If the connector is not in the tree when #328 lands, it connects through the plain `TcpStream` after the config-time class check and a follow-up replaces that line (ADR 0013 constraint). |
| #329 | `docs/deploy.md`, `docs/config.example.toml` and `docs/config.docker.toml` document `[mode]` (ceiling) and the fixed config path that the agent tooling reads; the compose example keeps `privacy`. |
| #341 | Takes the next ADR number. ICE servers are purpose `ice_server`, rows E6 (LAN, tailnet: `privacy`) and E7 (public: `full`); **no ICE server is contacted unless `decide` allows it** (ADR 0008's sentence becomes this rule); its UDP goes through `Connector::datagram`'s sibling for ICE, which #341 specifies; **that socket sends to several servers of different classes, so #341 decides each send by its destination and revokes by (purpose, class) of each destination**; **WebRTC peer media** (viewer candidates, TURN relaying) is not an ICE-server contact and **needs its own purpose and row, decided by #341's amendment; until then it is denied, since a purpose with no row fails closed** (ADR 0008 defers it to this ADR); WebRTC signalling stays on the TLS listener. |
| epic #25 | Row E12: a cloud model call needs `agents`, is opt-in per feature, goes through the connector, and the feature's opt-in **names the payload class** it sends (metadata, snapshot, clip; none by default is this ADR's design, opt-in is the owner ruling 2026-12-12). A model server on the LAN is row E12b (`agents`; `Loopback` and LAN). |
| #346 to #370 | #346 encodes 2.1 and 2.2 and the 4.2 order. #349 adds the datagram path and the 16-answer cap. #350 is 4.4. #352 is option 4.6 (IP literal, TCP only). #354 uses the list of 4.7 and measures each path. #356 and #357 implement the section 5 watch and fail-closed. #359 and #360 use the codes of section 5. #362 adds the `strace` layer (4.8). #363 and #364 are section 8 (#364 owner-installed). #365 is 9.4; #366 is 9.3 with the location and mapping change decided there; #367 is `scripts/verify provenance check` and `mark`, **also run by `scripts/gate`**; #368 is 9.5.4; #369 mirrors this ADR and edits SEC-11 (9.8); **#370 is a mirror only (9.7)**. |
| ADR 0001, 0002 (section 4), 0004 (sections 8, 9), 0009 (6.4, 6.5), 0012, 0013 | Back-reference lines are added to each header by this PR. ADR 0013's "inventory needs one row" is E5. ADR 0012's section 8 requirements E1 to E4 are met by 4.2 (E1 and E2 by `egress` being the only socket maker, E3 by 4.3, E4 by ADR 0016's client). |

## Consequences

- **Easier:** one place to read what can leave the host (2.2); a new destination cannot ship without a table row and a mode; a stolen admin session cannot raise the mode above the host's ceiling; tests are table-driven from one literal.
- **Harder:** every outbound call takes a `C: Connector` generic, which touches `onvif`, `ingest`, `restream`, `cli` and the vendor crates; `retina` stays an exception handled by the IP-literal rule and a pin test; configuration must be written in the order *ceiling, mode, key*.
- **Must now be done:** the tickets #346 to #370; the owner installs the hook drafts of #364, the allow-list of #366 ; `scripts/gate` gains the provenance step.
- **Optional hardening, not relied on:** deploy the container with an egress-restricted network or a host firewall allowing only the camera VLAN, and run cloud agents on a different host than the deployment, so that "agent tooling can edit the mode" is not possible at all.
- **Cost accepted:** the ledger asks the controller to record rows (an extra command per agent run), and a rebased branch needs its commits recorded again.

## Residual risks

1. **DNS queries for camera names** leave for the system resolver (E13). A name in the camera record is sent to whatever resolver the host uses, which may be a public one. Mitigations that do not need a change here: use IP literals (ADR 0013 already requires one for the restream). Rejected: refusing names in `privacy`
   (breaks every owner who uses DHCP names). A future key `egress.ip_literal_only` is possible.
2. **The vendored retina is not linted.** The IP-literal rule and the pin test constrain it, and the `strace` layer observes it, but a future retina update that adds a dial site is caught by the pin test only when it is run, and only if it adds a dial primitive, a caller of the connect path or a spawned task (a redirect or keepalive reconnect through the existing connect path with no new caller is not caught); retina's own internals are not proven; a camera-named `Transport source=` address is the UDP vector, closed only by never building `Transport::Udp`, which a test checks.
3. **The guard is best effort** (ADR 0001 gaps). Agent tooling's mode check is a safety net against mistakes; an agent with a shell as the operator can run `wardenlens mode set` within the ceiling or edit the host file (section 8).
4. **A proxy hides the client.** A trusted or on-host reverse proxy (other than the tailnet proxy listener, which is judged by arrival) that does not forward the client address makes the proxy's class the only one seen, so a public reverse proxy on the host can serve internet clients while the mode says `privacy`. What `tailscale serve` forwards is not documented and is **not read** by design (ADR 0015 section 4).
5. **Redaction is value-based.** `vault redact` removes vault values, not event times, counts or ids (section 8); a cloud agent in `agents` sees those.
6. **The ledger is a declaration** (9.1) and the model id is the harness's configuration, not a vendor attestation. Model identity is not verified, and no signature of an owner commit is checked beyond GitHub's `web-flow` one (9.4).
7. **Host-level and child-process traffic** (OS updates, time sync, container pulls, `tailscaled`, any tool a child process runs) is outside the connector and the lint. The `strace -f` layer sees child processes of the test run but not production hosts.
8. **A public camera's `ip_restricted` statement is not verified** (2.3).
9. **The mode table is the policy**: if a row is wrong the software obeys the wrong row. The table is reviewed with this ADR and every change to it is an ADR amendment.
10. **Owner identity rests on GitHub and the token** (9.4). The controller host uses the owner's account and token (owner ruling 2026-12-12), so GitHub cannot tell the owner from an agent. **An `owner` row is not proof against a local process:** any process running as the operator's uid can append one to `ledger.tsv` (the chain is plain sha256) or drive `owner-record` through a pseudo-terminal, so the owner path's protection is the GitHub conditions plus the three `verify/*` statuses an owner PR still needs, all best effort (ADR 0001), and the ledger is the controller's own declaration (9.1). **Code run as the operator's uid, `scripts/gate` included, can steer anything the operator runs, the launcher of 9.6 too: it raises the cost and is not a boundary against that uid. An owner-exempt commit is only as trustworthy as the controller host.** The guard and settings deny for `ledger.tsv` writes, and an optional hardware-touch signing key, are owner actions (9.4, downstream table), not decided here.
11. **The model id is the harness's configuration** and the launch call can override `model:` (9.1); the alias map (9.3) fixes what an alias means, not which model ran.
12. **The purpose of an `EgressRequest` is chosen by the calling crate** (2.2 notes): a mislabelled request gets the wrong row. Review and the table test are the control; the type system cannot say what a request means.
13. **The lint is a pass-list of known dial paths** (4.7), so a path nobody listed, or an unmeasured entry (4.7 names which), is covered only by the other layers of 4.8.
14. **`Cgnat` egress in `privacy`.** The TAILNET rows (cameras E1, ICE E6, the health probe E4) allow `Cgnat` in `privacy`. On a host behind ISP carrier-grade NAT, a `100.64.0.0/10` address can belong to another ISP customer, and the classifier cannot tell the tailnet from it (ADR 0015 section 2). A camera or ICE server configured at such an address is reachable by that customer. The control is configuration, not a mechanism: the owner enters only addresses they mean.

## Owner answers (2026-12-12)

The eight questions of the first draft were answered the same day; the ADR now states the answers as decisions, each also in the rulings table.

1. **Allow-list:** frontier-class, listed by the owner; `claude-opus-5-5`, `claude-fable-5-2`, `claude-sonnet-5-5` now; other vendors' Opus-level ids filled in by the owner at #366.
2. **Mode storage:** option A (section 5).
3. **Camera at a tailnet address:** allowed in every mode (row E1; that it is treated like a LAN camera is design).
4. **LAN backup, notification and model targets:** each keeps its row's named mode (2.2; "for now" is design).
5. **Owner identity:** the owner's GitHub account (9.4; that GitHub verifies it, and the `web-flow` signature check, are design).
6. **Enforcement-set PRs:** merged by the owner (9.3, 9.8; "only" is design).
7. **Runtime-model payloads:** opt-in (the per-feature payload class and none-by-default are design; row E12, section 6).
8. **Failed mode read:** returns to the stored mode automatically (section 5; the next-good-read, log-line and no-audit-row details are design).

**Still open for the owner:** the ids and tiers of other vendors' models (#366).

## Unmeasured, and not read

- The workspace-crate `wrappers` ban in `deny.toml` (4.5); `serve` under `strace` (4.8); the clippy paths of 4.7 other than `connect`, `send_to`, `lookup_host`, `to_socket_addrs`, `HttpConnector`, `url::Url::socket_addrs` and the `#[expect]` suppression; unprivileged user namespaces on other hosts.
- The forwarded-address behaviour of `tailscale serve`, and how the tailnet is told from an ISP carrier-grade-NAT peer (both ADR 0015).
- The GitHub API fields of 9.4 (`pulls/{n}/commits` login and `verification` fields) are taken from GitHub's documented shape and were **not exercised** here (no network); #367 measures them against a throwaway PR.
- That `scripts/hooks-staged` pairing accepts a mapped installed path (a change to `hook-pairing.sh`, specified here and not made); the exact shape of the contributor guide text.
- GitHub branch-protection availability is taken from ADR 0001 (2026-11-22) and was not re-checked.
