# 0015. Remote access over Tailscale: no internet-visible port

- Status: proposed
- Date: 2026-12-12
- Ticket: #372 (epic #371)
- Amends: ADR 0004 section 9 (the bind rules: the mode ceiling, two new bind classes, `api.allow_public_bind`, the fate of `api.allow_cgnat_bind`; the
  health body gains the field `remote`), ADR 0008 section 8 (who is `Local` or `Remote`: the class of a tailnet peer is decided by the listener a
  connection arrived on, not by an address or a header), ADR 0009 sections 5.3, 8.1, 8.7 and 8.8 and open risks 5 and 9 (the proxy listener, the
  peer key behind `tailscale serve`, HSTS on the proxy listener, the answers ADR 0009 asked this ADR for).
- Constrains: ADR 0014 (#345, not merged: section 12 lists the rows it must carry), ADR 0013 section 2 (staging is not exposed), ADR 0016 section 5 row 23
  (the `tailscale serve` front end: not observed, section 15 M12).
- Number: 0015 was free. `origin/main` holds 0000 to 0013 and 0016 (checked 2026-12-12 on `docs/adr/`), no `origin/docs/*` or `origin/spike/*` branch
  carries an ADR 0014 or 0015, and the open spike for 0014 is #345. No clash.

Examples use `192.0.2.x`, `100.64.0.0/10` example addresses, `*.invalid`, `nvr.example.ts.net` and `owner@example.invalid` only (ARCH-7, SEC-6). No real
tailnet name, node key, auth key or address is written anywhere in this ADR.

**How the facts were obtained.** This author could not browse. The Tailscale and Headscale facts below were collected by the controller's web lookup on
**2026-12-12** and handed over in a file; each is cited as `[Kn]` with its URL (key in section 15) and "read 2026-12-12". **Anything the lookup did not
find is marked UNMEASURED and given an id `U1` to `U14`; the decisions are written so that none of them depends on an unmeasured fact, or the
dependency is named, given a fallback and made an owner measurement (section 15).** Facts about this repository were read from `origin/main` at
`428ee41` on 2026-12-12. `/proc/net/if_inet6` and `/proc/net/fib_trie` were read once on the development host (read only, no value recorded) to
confirm the formats in section 11. **Nothing was installed, joined to a tailnet, started or run against the live deployment, and no docker, port 8080,
`/srv/wardenlens`, `/etc/wardenlens` or real camera was touched.** Owner ruling of 2026-12-12: **no CI-only checks**: every check specified here (doctor
checks, exposure detection) runs locally with `scripts/gate` or `wardenlens doctor`.

## Context

Epic #371: Tailscale is the recommended way to reach a Wardenlens instance remotely, with no internet-visible port. Owner rulings of 2026-11-29, reflected
exactly (quoted from the ticket):

| ruling | where this ADR reflects it |
|---|---|
| Tailscale is the recommended default for remote access. | Decision 1; `remote.access` is the one documented remote setting (section 6). |
| Remote access works without a single internet-visible port. | Sections 1, 2, 11: no listener is public, and no wildcard covers a public address, below `full` (owner ruling Q1, 2026-12-12: public needs `full`); serve, not funnel; the doctor and a manual scan check it. Residual R3 (tailscaled's own UDP port mapping, U13) is stated, not hidden. |
| Tailscale peers (100.64.0.0/10, fd7a:115c:a1e0::/48) are allowed in every operating mode, privacy included. Tailscale coordination and DERP are the one named external dependency in privacy. Any other internet exposure needs mode `full`. | Section 3 (peer table: a tailnet peer is admitted in every mode), section 12 (the rows). **One interpretation, confirmed by the owner as ruling Q3 on 2026-12-12 ("by arrival"):** the ranges name tailnet peers, but an address in the ranges proves nothing by itself (ISP carrier-grade NAT shares 100.64.0.0/10; fd7a:115c:a1e0::/48 is not documented as a range, U10), so a peer is a "tailnet peer" because of the listener it arrived on. |
| HTTP uses TLS off localhost (ADR 0009, #275), on the tailnet too. | Decision 1: the browser leg is TLS terminated by tailscaled; the leg tailscaled to Wardenlens is plain HTTP on **loopback only**, which ADR 0009 section 8.1 permits. Headscale direct binds use the TLS listener of ADR 0009 (section 8). |
| Internet clients get fMP4 over wss, LAN clients get h2 HTTP live (ADR 0008). This ADR decides which class a tailnet peer is. | Decision 4: **`Remote`**, so wss. |

Facts about the code that shape the decisions (read 2026-12-12):

- `crates/wardenlens-core/src/config/bind.rs` is the one classifier. `BindClass` has `Loopback`, `Private`, `UniqueLocal`, `LinkLocal`, `Cgnat`,
  `Unspecified` and `Refused`. **There is no `Public` class: a global address is `Refused`, together with documentation space, multicast and reserved
  space.** `check_bind` takes only the two opt-in booleans; there is no mode.
- `crates/wardenlens-core/src/live/classify/mod.rs` (ADR 0008 section 8, #406) classes a peer from its TCP address and the presence of forwarding
  headers. **A trusted proxy with no forwarding header is classed by its own address** (its doc comment says so), so a loopback peer that is trusted and sends
  no `X-Forwarded-For` is `Local`. Behind `tailscale serve` that is exactly the failure #406's security round 2 named, **and whether serve sends
  `X-Forwarded-For` is not documented (U1).** Section 4 therefore does not use the header for the class at all.
- `docs/config.example.toml` shows `trusted_proxies = ["127.0.0.1/32"]` as an example. With `tailscale serve` that line is the hole above. Section 4
  forbids it, and #374 corrects the comment.
- `docs/config.docker.toml` listens on `0.0.0.0:8080` with `allow_unspecified_bind = true` inside the container (ADR 0004 section 9, ADR 0009 section 8.8).
  The owner's ruling Q1 (2026-12-12, below) judges that case by what the wildcard covers, not by the literal `0.0.0.0` (section 2).
- The cli already depends on `hyper` with `client` and `http1`, on `hyper-util` with `tokio`, on `tokio` with `net` (which has `UnixStream`) and on
  `serde_json`. No new crate is needed (section 13).

## Facts and what is unmeasured

Documented (source key in section 15; all read 2026-12-12):

| id | fact | source |
|---|---|---|
| F1 | Serve adds `Tailscale-User-Login`, `Tailscale-User-Name`, `Tailscale-User-Profile-Pic` and strips them if the incoming request already has them; `Tailscale-App-Capabilities` with `--accept-app-caps` (v1.92+). The identity headers are absent for traffic from tagged devices and for Funnel. | K1 |
| F2 | HTTPS uses an automatically provisioned certificate; by default the device's Tailscale daemon terminates the HTTPS connection. The certificate is Let's Encrypt for `*.ts.net`. | K2, K3 |
| F3 | "Only `http://127.0.0.1` is supported for proxies"; `https://` and `https+insecure://` targets are also documented. | K2 |
| F4 | `tailscale cert` writes `--cert-file` and `--key-file`; 90-day certificate; "you are responsible for renewing the certificate" when using files; HTTPS must be enabled under DNS in the admin console; "your machine names and your tailnet DNS name will be published on a public ledger" (Certificate Transparency), for devices where `cert` is run. | K4, K3 |
| F5 | Funnel routes internet traffic through relays to a local service, the device terminates TLS; ports 443, 8443 and 10000 only; needs v1.38.3+, MagicDNS, HTTPS and a `funnel` nodeAttr in the policy; a port cannot serve both serve and funnel. | K5 |
| F6 | The IPv4 tailnet range is 100.64.0.0/10 (RFC 6598 CGNAT). `tailscale whois ip[:port]` gives the machine and user for a Tailscale IP and shows tags. | K6, K4 |
| F7 | `tailscale status --json` is marked "(WARNING: format subject to change)". The CLI has `--socket=<path>`. | K4 |
| F8 | `--tun=userspace-networking` is for non-root use; ICMP, SCTP and other non-TCP/UDP traffic is not relayed. | K7 |
| F9 | Auth keys are One-off or Reusable, with Ephemeral, Pre-approved and Tags; expiry 1 to 90 days (default and maximum 90). Node keys expire every 180 days by default; "key expiry for tagged devices is disabled by default". | K8 |
| F10 | Headscale supports MagicDNS, tags, subnet routers, exit nodes, SSH, node attributes, OIDC and peer relays. Serve and Funnel are linked to open Headscale issues, not listed as supported; `tailscale cert` support is not listed. | K9 |

**UNMEASURED (not in the lookup; none is relied on by a decision):**

| id | unmeasured | how the design avoids it | measurement |
|---|---|---|---|
| U1 | whether serve adds `X-Forwarded-For`, `X-Forwarded-Proto` or `X-Forwarded-Host` (K1 and K2 document neither) | the class and the throttle key never read them on the proxy listener (decisions 4, 5) | M1 |
| U2 | how serve sets `Host` | HSTS on the proxy listener is unconditional, `Origin` is compared with `api.allowed_origins` (decision 1) | M2 |
| U3 | whether serve passes WebSocket upgrades | **depended on** for tailnet live video; fallback in decision 1 | M3 |
| U4 | whether serve flushes streamed bodies and does not buffer them | **depended on**; same fallback | M4 |
| U5 | what serve speaks to the browser (h2?) and to the backend (h1 or h2c) | the proxy listener is HTTP/1.1 only (ADR 0008 section 4); an h2c backend would fail visibly | M5 |
| U6 | a unix-socket proxy target | the proof of the proxy by peer credentials (ADR 0009 risk 9) is therefore not available; not needed | M6 |
| U7 | serve under userspace networking | fallback to TUN in the tailscale container only (decision 7) | M7 |
| U8 | the Tailscale container image's environment variables (`TS_AUTHKEY`, `TS_STATE_DIR`, `TS_USERSPACE`, `TS_SERVE_CONFIG`) and whether it reads a key from a file | #384 must cite the image's documentation; the static test forbids the key in `environment:` and `.env` whatever the mechanism | M8 |
| U9 | the LocalAPI: socket path, request shape, `BackendState` values | the state model maps only exact strings and everything else is `unknown`; **`up` can never be reported falsely by an unknown string** (decision 10) | M9 |
| U10 | that `fd7a:115c:a1e0::/48` is a documented range (it appears only in examples in K4), and that a node cannot choose its own address (ADR 0009 section 5.3 asks this ADR to verify it) | no setting here relies on either: in the recommended setup no tailnet address is ever seen by Wardenlens (decision 4) | M10 |
| U11 | the tailnet policy syntax used in section 9, default-deny, the `funnel` attribute name, policy `tests`, and the Headscale policy format | #385 must validate the example against the documentation of the version in use | M11 |
| U12 | whether serve's TLS front end offers `X25519MLKEM768` (ADR 0016 row 23) | none; recorded as "not observed" | M12 |
| U13 | whether tailscaled asks the router (UPnP or NAT-PMP) for a mapping of its own UDP port | the "no Wardenlens port" criterion holds either way; residual R3 | M13 |
| U14 | whether serve-provisioned certificates publish names to Certificate Transparency like `cert` does (F4 says only for devices where `cert` is run) | assume yes (residual R4) | M14 |

## Options

**Item 1, the integration shape.**

| | A. `tailscale serve` to a loopback listener | B. Wardenlens binds the tailnet address, `tailscale cert` files, rustls with reload | C. `tailscale serve` as TLS-terminated raw TCP |
|---|---|---|---|
| TLS key material | none in Wardenlens | key and certificate files readable by the service (ADR 0009 section 8.3), renewed every 90 days by the operator (F4) | none |
| What Wardenlens sees | a loopback peer | the real tailnet address, but a Linux host accepts packets for any local address on any interface (author's knowledge, not measured here), so a LAN host that routes to the tailnet address can arrive with a forged source in the range (ADR 0009 risk 9) | a loopback peer |
| Proxy behaviour to depend on | U1 to U5 | none | whether serve offers this mode: not in the lookup |
| Interface not up at start | no effect | a bind to an address that does not exist yet fails or races the boot | no effect |
| Headscale | serve and `cert` unsupported or unlisted (F10) | `cert` unlisted; own certificate | unknown |
| Post-quantum key exchange | not ours, U12 | ours (ADR 0016), measured | not ours |

**Item 2, the wildcard and the Docker bridge.** Settled by the owner's ruling Q1 of 2026-12-12 (section 2); the options A, B and C of the first draft are dropped.

**Item 7, deployment.** H: `tailscaled` as a host package; S: a Docker sidecar sharing the network namespace.

## Decision

### 1. Integration shape: `tailscale serve` to a dedicated loopback listener (option A)

**Chosen: A.** Reasons: Wardenlens holds no tailnet certificate or key (no 90-day renewal, F4); a request arriving through serve has already been
authenticated by WireGuard and filtered by the tailnet policy, and Wardenlens never sees a raw tailnet source address, so the forged-source problem of
ADR 0009 risk 9 does not arise in the recommended setup; and the tailnet interface need not exist when Wardenlens starts. Option B is **not offered
for Tailscale**; it survives only as the Headscale fallback of section 8, which uses the existing TLS listener and certificate recipe of ADR 0009. Option C
is kept as the named fallback if M3 or M4 fail (it may not exist; M3 and M4 decide).

What the proxy is documented to do, and what the design assumes:

- **Identity headers (F1).** Serve strips and sets `Tailscale-User-*`; absent for tagged devices and funnel. **Ignored** (decision 5).
- **`X-Forwarded-*` and `Host` (U1, U2): unknown.** The class, the throttle key, and the cookie and `Origin` rules **do not read them** on the proxy listener.
  `Origin` is compared with `api.allowed_origins = ["https://nvr.example.ts.net"]`, never with `Host` (ADR 0008 section 6, ADR 0009 section 4.2).
- **HSTS (ADR 0009 section 8.7).** tailscaled adds none (ADR 0010 section 5 says so; **not in the lookup**, treat it as an assumption, M2). Wardenlens
  adds it. **Amendment to ADR 0009 section 8.7:** on a response to a request that arrived on the **proxy listener** the header is sent whatever the `Host`
  is, because that listener is by construction behind an https origin. This removes the dependency on serve leaving `Host` unchanged that ADR 0009 risk 9
  asked this ADR to check; a rewritten `Host` can no longer suppress HSTS. A browser ignores the header on a plain response, so a local process that
  reads it learns nothing.
- **Cookie and CSRF.** `secure_origin` is true because `api.allowed_origins` has an https entry (ADR 0009 section 8.7, row 3): `__Host-` `Secure` cookie.
- **Streaming and upgrades (U3, U4).** Tailnet live video is `wss` (decision 4) and needs serve to pass the HTTP/1.1 upgrade and to flush each
  binary message. **This is the one place a decision depends on an unmeasured fact.** M3 and M4 are therefore a precondition of the owner's acceptance (#389).
  If either fails: (1) try option C (raw TCP forward of the TLS-terminated stream; unmeasured, needs M3 and M4 again), then (2) the Headscale-style direct
  bind of section 8 on the tailnet address with the owner's own certificate. Nothing else in this ADR changes.
- **Browser and backend protocol (U5).** The proxy listener is plain HTTP/1.1 only (ADR 0008 section 4: the loopback plain listener stays `http1_only`, no
  h2c). The browser leg may be h2 or h1; WebSocket is a separate HTTP/1.1 connection or RFC 8441, neither of which Wardenlens depends on.
- **`tailscale funnel` is internet exposure** (F5): it needs the mode `full`. Wardenlens cannot prevent it (it is tailscaled's configuration): it is
  prevented by the tailnet policy (no `funnel` nodeAttr, section 9), detected where the LocalAPI allows (U9, section 11), and listed in section 12.
- **Certificate Transparency (F4, U14).** The node's name is published. The guide (#385) tells the owner to give the node a neutral name that says nothing
  about the site.

### 2. The listener set, and how a wildcard is judged

**Recommended configuration: internal (private) addresses plus Tailscale.** Internal IPs and the tailnet are allowed in every mode. The "old-fashioned
web page" (a public listener with TLS) is a **supported `full`-mode setup**, an explicit opt-in. **Owner ruling Q1, 2026-12-12 (verbatim):** "I think the
wording has got corrupted, the original idea was to listen to internal IP ranges and tailscale, except if the user has configured public address and direct
visibility. So recommended configuration is internal IPs only and tailscale, but project must support old fashioned web page as well if someone wants that."
Follow-up, same day: "Yes, public needs full". Consequences recorded: (a) a public address, or a wildcard that covers one, needs `full` and an explicit
public-bind key with TLS; (b) a wildcard is fine when everything it covers is private or tailnet; (c) the Docker case is judged by what the container can be
reached on, not by `0.0.0.0`. This replaces the epic's wording "no wildcard bind below `full`".

`api.listen` **stays one address.** The proxy gets its own key, `remote.proxy_listen` (section 6). Listeners per supported setup:

| setup | primary (`api.listen`) | proxy (`remote.proxy_listen`) | mode |
|---|---|---|---|
| L1 loopback only (development, today's default) | `127.0.0.1:P` plain | none | any |
| L2 LAN TLS (ADR 0009 section 8.4) | LAN address `:P`, TLS | none | any |
| L3 host `tailscaled` (host service or `network_mode: host`) | `127.0.0.1:P` plain, or a specific LAN address with TLS | `127.0.0.1:Q` plain, `remote.access = "tailscale"`; serve target `http://127.0.0.1:Q` (F3) | any |
| **L4 Docker sidecar (decision 7, the default)** | `0.0.0.0:P` inside the container with TLS and `allow_unspecified_bind`, **judged below**, or loopback only | `127.0.0.1:Q` inside the shared network namespace | any |
| L5 Headscale without serve (section 8) | the tailnet address `:P`, TLS, `api.allow_cgnat_bind = true` | none | any |
| **L6 public web page** (old-fashioned) | a `Public` address, or a wildcard covering one, `:P`, TLS, `allow_public_bind = true` (and `allow_unspecified_bind` for a wildcard), `allowed_origins` of the public name | optional | **`full` only** |

`remote.proxy_listen` is a loopback address (checked as a loopback class, any mode), plain HTTP, never TLS, and **never the same address and port as
`api.listen`**. A request that arrives on it is **by definition a tailnet request** (decision 4). It is the one change that makes the class independent of
U1. A local process can also connect to it; that process is classed `Remote` (the fail-safe class) and must still authenticate, so a local process gains nothing.

**How a wildcard is judged (the exact rule).** A wildcard is `0.0.0.0`, `::` or `::ffff:0.0.0.0`. The set it **covers** is every address of every interface
in the process's own network namespace: for `0.0.0.0` the IPv4 ones; for `::` and `::ffff:0.0.0.0` both families (Linux dual-stack default; the task
confirms it with the socket option it sets). The set comes from the interface list of section 11 (`/proc/net/if_inet6` and `/proc/net/fib_trie`, no crate).
Each covered address is classed by the one classifier. Verdict, a pure function in core that takes the list as an argument (core does no I/O):

| covered set | below `full` | `full` |
|---|---|---|
| only `Loopback`, `Private`, `UniqueLocal`, `LinkLocal`, `Cgnat`, `TailnetV6` | **accepted**, needs `allow_unspecified_bind`, TLS (a wildcard is never loopback) and non-empty `allowed_origins` (ADR 0009 section 8.2) | same |
| at least one `Public` address | **refused**, error `WildcardCoversPublic` | needs `allow_public_bind` as well as `allow_unspecified_bind`, TLS |
| the list could not be read, or exceeded its cap | **refused**, error `WildcardUnjudged` (fail closed: use a specific address) | accepted as in the first row only if `allow_public_bind` is also set |

`Cgnat` and `TailnetV6` count as tailnet: an ISP carrier-grade NAT address on an interface of the host would be judged the same (residual R11; the doctor
reports `cgnat_bind` for a listener on one, not for a wildcard).

**When the judgement is made, and what happens when an address appears later.** (1) **At serve start, before any bind** (exit 2, the port stays free): config
load cannot do it because it reads no interface, so config load applies the static rows of section 3 and `wardenlens serve` applies the wildcard rows. (2) **On
every accepted connection, by the connection's own local (destination) address** (the accept loop reads it from the socket, no I/O): a connection whose
local address is `Public` is closed unread below `full`, exactly as a `Public` source is (section 3, peer table). That enforces the rule at once when a
public address appears after start (a global IPv6 address from router advertisement, a hot-plugged interface), with no timer in the safety path.
(3) A timer (30 s, a `/proc` read, no netlink) re-runs the judgement for **reporting only**: on the first change to "covers a public address" below `full` it
logs one `warn` line without an address, and `wardenlens doctor` reports `wildcard_global_interface`. The listener is **not** closed (LAN access must not
depend on an address elsewhere), because rule (2) already refuses every connection to that address.

**Docker.** Inside a bridge container the namespace holds only container interfaces (a private address, loopback, and `tailscale0` under TUN), so a
wildcard there is accepted below `full`: that is the intended outcome, since the container can be reached only on those addresses. **What the container
cannot see is where the host publishes the port** (R9): a compose `ports:` entry on a public host address is invisible from inside. Defences: the compose
default publishes on `127.0.0.1` or one named LAN address, never `0.0.0.0` (#384's static test, mutants for `0.0.0.0:P:P` and a bare `P:P`); the source rule
refuses a public peer when Docker's NAT keeps the peer's address (it does not behind `docker-proxy`, ADR 0009 section 5.1: that is why the manual scan of
section 11 is the check for a published port). `docs/config.docker.toml` keeps `0.0.0.0` and `allow_unspecified_bind = true` and passes the default-mode
config check; no compose edit is forced by this ADR.

**Migration for an existing deployment (no site values).** (1) Choose a setup of the table. (2) Docker bridge users change nothing in `api.listen`; they add
`[remote]` and the sidecar of decision 7 if they want remote access, and check the published address (never `0.0.0.0`). (3) A bind on a `fd7a:115c:a1e0::/48`
address now needs `allow_cgnat_bind` (section 3). (4) A deployment that is public on purpose raises the mode to `full` (ADR 0014) and sets `allow_public_bind = true`. (5) Run
`wardenlens config check` and `wardenlens doctor`. (6) The owner migrates the live deployment **before** any build with these rules is deployed to it
(#375 security note, #389).

### 3. Bind rules (amends ADR 0004 section 9) and the one table

The classifier (core, `bind.rs`) gains two classes carved out of today's:

- **`TailnetV6`**: `fd7a:115c:a1e0::/48`, carved out of `UniqueLocal` (tested first, as ADR 0008 section 8 already does for the client list).
- **`Public`**: a global unicast address carved out of `Refused`. v4: everything outside the IANA special-purpose registry (at least `0/8`, `10/8`, `100.64/10`, `127/8`,
  `169.254/16`, `172.16/12`, `192.0.0/24`, `192.0.2/24`, `192.88.99/24`, `192.168/16`, `198.18/15`, `198.51.100/24`, `203.0.113/24`, `224/4`, `240/4`; the task copies the registry).
  v6: `2000::/3` minus `2001::/23`, `2001:db8::/32`, `2002::/16` and `3fff::/20`. Pass-list: anything not named stays `Refused`. The embedded-IPv4 forms
  the module refuses today (6to4, Teredo, NAT64 and IPv4-compatible) stay `Refused`, and `::ffff:a.b.c.d` is classed by its IPv4 form as today.
  A documentation address is never `Public` (a documentation address is `Refused` in every mode).

**Bind classes accepted per mode.** `T` = TLS required (ADR 0009 section 8.1, unchanged and layered under this table: a bind passes both). "needs `k`"
= the explicit key.

| bind class (`api.listen`) | `privacy` | `agents` | `backup` | `full` |
|---|---|---|---|---|
| `Loopback` | yes, plain allowed | yes | yes | yes |
| `Private`, `UniqueLocal`, `LinkLocal` | yes, T | yes, T | yes, T | yes, T |
| `Cgnat`, `TailnetV6` | yes, T, needs `allow_cgnat_bind` | same | same | same |
| `Unspecified` (wildcard) | judged by what it covers (section 2): accepted if all private or tailnet, needs `allow_unspecified_bind`, T, non-empty `allowed_origins`; **refused if it covers a `Public` address or the list is unreadable** | same | same | as the first row, and with a covered `Public` address also needs `allow_public_bind` |
| `Public` | **refused** | refused | refused | needs `allow_public_bind`, T (the supported public web page, L6) |
| `Refused` (documentation, multicast, reserved, embedded-IPv4 forms) | refused | refused | refused | **refused** |
| `remote.proxy_listen` | loopback only, plain, needs `remote.access = "tailscale"`, in every mode | same | same | same |

`full` permits a public listener, or a wildcard that covers a public address, **only with its explicit key and TLS**; it never relaxes TLS, never admits `Refused`, and never turns on by
itself. **Fate of `api.allow_cgnat_bind`: kept, unchanged in meaning, not implied by `remote.access`.** The Tailscale path needs no tailnet bind at all.
The key now also covers `TailnetV6` (a bind that used to pass as `UniqueLocal` without it now needs the key: a one-line regression noted in the migration).
It stays ungated by mode because it is the owner's explicit statement that the address belongs to a VPN, which only the Headscale fallback needs
(owner ruling Q3, 2026-12-12); an ISP carrier-grade NAT address bound with it is reachable by the ISP's other subscribers, which the doctor says (section 11, `cgnat_bind`).

**Refusal message (exact format, no address, ERR-5, ERR-6).** One typed variant, `BindNeedsMode { key, class, needed, current }`, rendered as

```
api.listen needs mode full (current: privacy): a public listen address is internet exposure. Use Tailscale instead: set remote.access = "tailscale" and listen on loopback or a LAN address
api.listen needs mode full (current: agents): a wildcard listen address that covers a public address is internet exposure. Use Tailscale instead: set remote.access = "tailscale" and listen on loopback or a LAN address
```

`class` is the fixed text `public` or `wildcard that covers a public`; `current` is the effective mode (#357). The first sentence has the shape of #347's
`NeedsMode` message so one test pattern covers both. The public-address refusal is at config load; the wildcard refusal is at serve start (section 2); both
come **before** any bind (exit 2, the port stays free, #381). `WildcardUnjudged` reads `api.listen is a wildcard and the host's interface addresses could
not be read: listen on a specific private address`. In `full`, a public address without its key reads `api.listen needs api.allow_public_bind`, naming the
key, no address.

**Peer classes admitted per mode (the inbound table for #358, and for ADR 0014).** The peer class is **where the connection arrived and what its source
address is**. `Local` and `Remote` are the ADR 0008 live classes.

| peer | `privacy` | `agents` | `backup` | `full` | live class |
|---|---|---|---|---|---|
| source `Loopback`, on any listener except the proxy listener | admit | admit | admit | admit | `Local` (but see forwarding headers, ADR 0008 section 8) |
| source `Private`, `UniqueLocal`, `LinkLocal` | admit | admit | admit | admit | `Local` if in `live.local_networks`, else `Remote` |
| **connection on `remote.proxy_listen` (a tailnet peer)** | **admit** | **admit** | **admit** | **admit** | **`Remote`** (ruling: tailnet peers in every mode) |
| source `Cgnat` or `TailnetV6`, on a listener whose own class is `Cgnat` or `TailnetV6` (the Headscale bind, section 8) | admit | admit | admit | admit | `Remote` |
| source `Cgnat` or `TailnetV6`, on any other listener (ruling Q3) | refuse | refuse | refuse | admit | `Remote` |
| source `Public` (including through a router port forward that reaches a private bind) | refuse | refuse | refuse | admit | `Remote` |
| connection whose **local (destination) address** is `Public` (a public address that appeared after a wildcard bind, section 2) | refuse | refuse | refuse | admit | by the source |
| source `Refused` (documentation, multicast, reserved) | refuse | refuse | refuse | refuse | n/a |

A refused peer is closed before any TLS or HTTP byte is read (#358). The `Public` row is the defence that matters most for item 11: **a router port
forward cannot reach Wardenlens below `full`** (the UPnP check of section 11 reports the forward itself), even to a listener bound to a private address, because the source of the forwarded connection is public. The
inbound gate counts such refusals and logs one rate-limited line without an address (#358, #381).

### 4. Peer handling (amends ADR 0008 section 8)

- **A tailnet peer is `Remote`.** Its live transport is the WebSocket (`wss`), never HTTP live. Reasons: the ruling pairs internet clients with fMP4 over wss; a tailnet
  client may be relayed (DERP) over the internet; and whether serve flushes an h2 stream is unmeasured (U4), while `wss` is the transport that must work
  anyway. All tailnet users share the `Remote` pool of ADR 0008 section 7 (`live.remote_streams`, default 8; `remote_streams_per_principal`, default 4).
- **How a tailnet peer is told from an ISP carrier-grade NAT peer.** **Not by address.** 100.64.0.0/10 is shared with ISP subscribers (F6), `whois` is not a
  property of a socket, and `fd7a:115c:a1e0::/48` is not a documented range (U10). A tailnet peer is a connection **accepted on `remote.proxy_listen`**:
  the only process that can connect from the tailnet to that listener is `tailscaled`, and only for traffic that WireGuard authenticated and the tailnet
  policy admitted. The classifier gains one input, the arrival (`Direct` or `TailnetProxy`), set by the accept loop from the listener, never from a header.
  `TailnetProxy` is `Remote` whatever the peer address and whatever the forwarding headers say, and **forwarding headers, `X-Forwarded-For` included, are
  not read at all on that listener.** A direct source in the Tailscale ranges follows the peer table above.
- **`fd7a:115c:a1e0::/48` is `TailnetV6`**, a class of its own. It is never classed `Local` by address: a LAN host that claims a source in it gets `Remote`
  and, off a tailnet-bound listener, is refused below `full`. The ADR 0008 `tailnet_networks` list keeps its role for the live classifier and is checked first.
- **`api.trusted_proxies` and loopback.** With `remote.access = "tailscale"`, **config load refuses a `trusted_proxies` entry that contains a loopback
  address or the proxy listener's address** (typed error naming the key). Trusting loopback is the #406 hole: whether the header exists is U1. Other
  trusted proxies (a LAN reverse proxy) keep ADR 0008 section 8 unchanged.
- **Misdirected serve.** If the owner points serve at the primary listener instead of the proxy listener, a request from a tagged device with no header is
  `Local`. Two defences: (1) a request carrying any `Tailscale-*` header on a non-proxy listener is `Remote` (presence only, never the value, like the
  forwarding headers); (2) #384's static test asserts that the serve target port equals the proxy port. **Residual R2:** a tagged client through a serve
  mapping pointed at the primary listener is not caught. It is the owner's configuration, and `wardenlens doctor` reports it where the LocalAPI allows (U9).
- **Throttle key (ADR 0009 section 5.3, risk 5).** A proxy-listener connection has **its own peer key**, separate from the loopback key, so a tailnet
  attacker no longer collides with the host's own browser. Within the tailnet all users share it, and ADR 0009's residual stands, narrowed: **one tailnet
  device running one login at a time can make new tailnet logins answer `503`** (recovery: the CLI, ADR 0009 section 5.1). It is **accepted (ruling Q2)** because the
  only fix is to trust `X-Forwarded-For`, which a local process can forge and which may not exist (U1). If M1 shows the header is sent and the owner accepts
  that a local process picks its bucket (a risk that exists only on a shared host; in the sidecar the network namespace holds only wardenlens and tailscale), a
  later amendment may add `remote.trust_forwarded_for`. It is not built.
- **Tailnet address assignment and interface of arrival (ADR 0009 risk 9, U10).** Not verified: the lookup does not document either property. In the
  recommended setup **no tailnet address is trusted**: nothing keys on a tailnet address and nothing classes by one. The full-address key of ADR 0009 section
  5.3 applies only to direct sources in the range on a tailnet-bound listener (Headscale, section 8). That path's residual is R5.

### 5. Identity headers: ignored

`Tailscale-User-Login`, `-Name`, `-Profile-Pic` and `Tailscale-App-Capabilities` are **never mapped to a principal and never change the class**. Reasons:
absent for tagged devices and funnel (F1), so a mapping would be an authentication path that depends on who is asking (SEC-10: one authentication layer);
**any local process can connect to loopback and send a forged value, and the proxy listener is loopback** (record this as the reason, not a footnote); the
login (ADR 0009) and the bearer token are the only credentials. Consequences: (1) the headers are added to the sensitive-header set of the trace layer so
the owner's e-mail address never reaches a log (a task, section 14); (2) the presence of any of them off the proxy listener is a `Remote` marker
(decision 4); (3) #383 proves a request with `Tailscale-User-Login: owner@example.invalid` and no token is `401`. A future "sign in with the tailnet"
feature needs its own ADR and a proof of the proxy that U6 does not give today.

### 6. Config

| key | default | validation | mode row (input for ADR 0014 and #347) |
|---|---|---|---|
| `remote.access` | `"none"` | exact lowercase `"none"` or `"tailscale"`; any other text refused without echoing it; a typed `RemoteAccess` enum | `NO_EGRESS_KEYS` (tailscaled's traffic is not Wardenlens's egress, section 12) |
| `remote.proxy_listen` | `127.0.0.1:8081` | a socket address of class `Loopback`, port nonzero, not equal to `api.listen`; **refused when set and `remote.access = "none"`** (no silent ignore) | `NO_EGRESS_KEYS` |
| `remote.tailscaled_socket` | `/var/run/tailscale/tailscaled.sock` (the convention; U9) | absolute, canonical, not inside a recording root, the database directory or the secrets directory (the existing path rules); used only when `remote.access = "tailscale"` | `NO_EGRESS_KEYS` (local IPC) |
| `api.allow_public_bind` (new) | `false` | only meaningful for class `Public` or a wildcard covering one; `true` with a static class that is not `Public` and not a wildcard refused (a stale key is an error) | `MODE_GATED_KEYS`: **`full`** |
| `api.allow_unspecified_bind` (existing) | `false` | as today; the wildcard verdict of section 2 applies at serve start | `NO_EGRESS_KEYS` (a wildcard over private addresses is allowed in every mode; over a public one `api.allow_public_bind` is the gated key) |
| `api.allow_cgnat_bind` (existing) | `false` | as today, plus `TailnetV6` | `NO_EGRESS_KEYS` (ruling Q3) |

Probe interval (15 s), timeout (2 s) and response cap (1 MiB) are constants, not keys (CHG-3). **`remote.access = "tailscale"` makes none of the
bind refusals weaker:** it permits only the proxy listener.

### 7. Deployment

**Both are supported.** Compose is the documented default (S), because ADR 0013 already deploys by compose.

**S, the sidecar.** Constraints, in this order:

1. Serve proxies only to `http://127.0.0.1` (F3), so Wardenlens must share the tailscale container's network namespace: `network_mode: "service:tailscale"`
   on the wardenlens service (Docker's rule that `ports:` is then invalid is the author's knowledge, not run here). The LAN port, if any, is published by
   the **tailscale** service, on a named LAN address, **never `0.0.0.0` and never 443** (#384 mutants flag `0.0.0.0:443:443` and a bare `443:443`).
2. **Userspace networking first** (`--tun=userspace-networking`, F8: non-root, `cap_drop: [ALL]` kept on both services). Serve under userspace is U7; the
   fallback is TUN on the tailscale service only (`/dev/net/tun`, `cap_add: [NET_ADMIN]` there, never on wardenlens). Both documented, M7 picks.
3. **State volume.** Holds the node key, so it is a secret: its own volume (not the wardenlens state mount), mode `0700`, owned by the container's
   non-root user where the image allows it (U8), **excluded from backups**, never mounted into wardenlens. The LocalAPI socket directory is a separate
   volume shared with wardenlens (read the socket, nothing else). Compromised wardenlens could try mutating LocalAPI calls (their authorisation is
   unmeasured, U9): the probe only ever issues `GET`, and the tailnet policy has no `funnel` attribute, so even a successful mutation cannot open funnel.
4. **Image pinned by digest**: `image: <name>@sha256:<64 hex>`; the digest is the owner's choice at deployment time (not chosen here, not measured).
5. **Auth key.** One-off, **tagged** (`tag:nvr`), pre-approved, **non-ephemeral**, expiry as short as is practical (1 to 90 days, F9; the key is used once
   and then deleted), delivered as a **Docker secret file**, never in config, `environment:` (`docker inspect` shows it), `.env` or logs. A tagged node has
   key expiry disabled by default (F9), so the NVR does not drop off the tailnet after 180 days; the residual is that stolen state is permanent access until
   the owner removes the node (R6). Reusable keys are not used (a stolen reusable key mints nodes). How the image reads a key from a file is U8: if it
   cannot, the fallback is an interactive `tailscale up` login whose URL is read from the container, no key ever created (it expires in 180 days unless
   tagged; the guide says so).
6. The serve configuration is a file in the sidecar's mount, written by #384: one HTTPS handler on 443 to `http://127.0.0.1:Q`, **no funnel entry**.

**H, the host package.** `tailscaled` as an operating-system package (nothing is shipped, out of scope); Wardenlens runs as a host service or in
`network_mode: host` with a specific LAN address (ADR 0009 section 8.8 option b, discovery works); serve targets the proxy port; the LocalAPI socket is the package's.

### 8. Coordination server: Headscale

Headscale removes the dependency on Tailscale Inc's coordination service (and DERP, if the owner configures its own relay map: how the default map behaves is
unmeasured, so privacy-minded owners must check). Documented (F10): MagicDNS, tags, node attributes, OIDC. **Serve and Funnel are linked to open issues,
and `tailscale cert` is not listed, so the recommended path is unmeasured on Headscale (M14).** What changes for a Headscale owner:

1. Try the same serve setup; the doctor and #389's checks (the same list) tell the owner if it works.
2. If not: **L5**. Wardenlens's own TLS listener (ADR 0009 section 8) binds the node's tailnet address (`api.allow_cgnat_bind = true`, class `Cgnat` or
   `TailnetV6`), with a certificate from the owner's own CA (ADR 0009 section 8.4 recipe) or ACME, and `allowed_origins` of that name. Clients are `Remote`.
   Peers arriving on that listener are admitted in every mode (peer table). The Tailscale-specific code (probe, funnel) is off; `remote.access = "none"`.
3. Residuals: R5 (the weak host model, U10): a host firewall rule dropping the tailnet address on any interface but the tailnet's is recommended in the
   guide; Headscale's policy syntax is U11.

### 9. Tailnet ACLs

Rules: only the owner's devices reach the NVR (by group or tag); only port 443; the NVR initiates nothing (no rule with `src: tag:nvr`; tailnet policy is
default deny, U11); no `nodeAttrs` entry grants `funnel`. The NVR's own control-plane and relay connections are tailscaled's egress, not tailnet traffic.
Synthetic example, **syntax unmeasured (U11), #385 validates it**:

```jsonc
{
  "groups":    { "group:owner": ["owner@example.invalid"] },
  "tagOwners": { "tag:nvr": ["group:owner"] },
  "acls": [
    // owner devices reach the NVR on 443 only
    { "action": "accept", "src": ["group:owner"], "dst": ["tag:nvr:443"] }
  ]
  // no rule has src tag:nvr, so the NVR cannot initiate to any peer
  // no nodeAttrs "funnel" entry, so funnel cannot be enabled on this node
}
```

`tests` blocks for the policy (U11) are recommended if the version supports them: they run locally in the admin tooling, not in CI.

### 10. Failure modes and health

- **Source of state.** The tailscaled LocalAPI over the unix socket at `remote.tailscaled_socket`: **local IPC, not egress**. An HTTP/1.1 `GET` of the status
  with a 2 s timeout every 15 s, a 1 MiB response cap, and only one field read (`BackendState`). The path, request shape and values are U9 and the CLI marks
  `status --json` as unstable (F7), so the mapping is a pass-list.
- **State (`RemoteState`, wire names fixed):**

| wire value | when |
|---|---|
| `not_configured` | `remote.access = "none"`; the socket is never opened |
| `up` | the socket answered and `BackendState` is exactly `Running` |
| `login_required` | exactly `NeedsLogin` or `NeedsMachineAuth` |
| `down` | the socket is missing, refused, or timed out, or exactly `Stopped` |
| `unknown` | anything else: another string, an over-long or malformed body, an empty string |

  The strings are the author's knowledge (U9), **not in the lookup**; a wrong string yields `unknown`, never a false `up`. `up` means "tailscaled is running",
  **not** "the serve mapping to the proxy port exists", which is not checked in v1 (R7; the manual check is in #389).
- **Health body (amends ADR 0004 section 9).** `GET /api/v1/health` gains `"remote":"<wire value>"`, **unauthenticated** like `mode` (epic #343 ruling 5) and
  `ui`. Values only: no address, name or key. Residual R8: a LAN peer learns that remote access is configured, and when it is down. The container
  healthcheck still keys on `status` only: **tailscale down never makes the container unhealthy.**
- **Tailscale down, or tailscaled absent at start:** `serve` starts, the LAN listener is unaffected, health says `down` (or `unknown`), the probe retries
  forever, one log line per state change (the value only). **LAN access never depends on tailscale.**

### 11. Exposure detection: `wardenlens doctor`

Doctor runs only when the owner runs it. Apart from the UPnP check below, which talks to the LAN gateway only, it makes no network connection: no what-is-my-IP and no STUN (a dial counter of 0 outside the gateway is asserted by #379). Finding ids are fixed (the JSON output uses
them): 

| id | severity | what | how |
|---|---|---|---|
| `public_bind` | warn | a listener of class `Public` (only reachable in `full`) | config |
| `wildcard_global_interface` | warn | a wildcard listener while a local interface has a `Public` address | config plus interface list |
| `cgnat_bind` | warn | a listener of class `Cgnat` or `TailnetV6` | config |
| `funnel_enabled` | warn | funnel is on for this node | LocalAPI if it answers (U9), else `funnel_unknown` |
| `funnel_unknown` | info | the funnel state could not be read; the policy is the control | n/a |
| `remote_down`, `remote_login_required` | warn | the state of section 10 | probe |
| `mode_full_exposure` | info | the mode is `full`, so internet exposure is permitted | config |
| `upnp_mapping_to_wardenlens` | warn | an enabled TCP port mapping on the router points at one of this host's addresses and one of our listener ports | UPnP, below |
| `upnp_mapping_to_host` | info | an enabled mapping points at this host on another port (for example tailscaled's UDP port, U13) | UPnP |
| `upnp_unknown` | info | no gateway answered, or its answer was refused, hostile or over a bound: never reported as clean | UPnP |

Warnings give exit 1; info never changes the exit; a config error is exit 2 (#379). **Interface enumeration needs no crate:** read
`/proc/net/if_inet6` (one line per address: 32 hex digits, index, prefix length, scope, flags, name) and the `Local:` table of `/proc/net/fib_trie`
(a line `|-- <address>` followed by `/32 host LOCAL`), both observed on 2026-12-12, each capped at 4 MiB (over the cap: the check is `unknown`, reported as
info, never as clean), Linux only. A port in core (`InterfaceAddrs`) lets the tests use a fake; the adapter is cli code with a table test over synthetic
files. **Docker blind spot (R9):** inside a container the list shows container interfaces, never the host's public address, so `wildcard_global_interface` is
silent there; the container's published address is checked statically (#384) and by the manual scan.

**UPnP/IGD detection (#386): implemented, in every mode (owner ruling Q4, 2026-12-12, which reverses this ADR's first draft).** It is LAN only and never
touches the internet; it runs only inside `wardenlens doctor` (`--no-upnp` skips it); `serve` never runs it. Specification, all bounds constants:

- **Discovery.** One UDP `M-SEARCH` to `239.255.255.250:1900`, multicast TTL 1, search targets `urn:schemas-upnp-org:device:InternetGatewayDevice:1` and `:2`,
  `MX: 2`, from an ephemeral port. Listen **3 s** in total; at most **8** datagrams of at most **2 KiB**; anything else is dropped. A response counts only if its
  **source address is `Private` or `LinkLocal`** (a public source is ignored).
- **`LOCATION`.** It must be `http://<IPv4 or IPv6 literal>:<port>/<path>`, at most 256 bytes, **no DNS, no redirect, no `https`**, and **the literal must equal the
  datagram's source address** (a LAN device cannot point doctor at a third host: no SSRF). It is fetched with the hyper client already in the cli, timeout 2 s,
  body cap **64 KiB**.
- **Parsing hostile router XML.** A hand-written bounded scanner in core (pure, takes bytes): reject any `<!DOCTYPE` or `<!ENTITY` (no entity expansion; only the
  five predefined entities are read, any other `&` is plain text), nesting depth at most **16**, at most **2000** elements, element text at most **256**
  bytes, attributes ignored, input must be valid UTF-8; any violation is a typed error and the answer `upnp_unknown`. It extracts the `controlURL` of the first
  service of type `urn:schemas-upnp-org:service:WANIPConnection:1`, `:2` or `WANPPPConnection:1`, which must be a path of at most 256 bytes on the same host and port.
- **The one action.** `GetGenericPortMappingEntry` (read only), by SOAP `POST` to that path with `SOAPAction` for the service type found, `NewPortMappingIndex` from
  **0 up to at most 127** (128 entries): stop at the first SOAP fault (714 `NoSuchEntryInArray` is the normal end) or any non-200, **2 s per request, 15 s
  in all, 16 KiB per response**. No other action is ever sent: **`AddPortMapping`, `DeletePortMapping` and `GetExternalIPAddress` are never built** (a test
  asserts the action name of every request; the last would put the public address into the process). Fields read: `NewInternalClient` (an IP literal, else the
  entry is skipped), `NewInternalPort`, `NewExternalPort`, `NewProtocol`, `NewEnabled`; the description and lease are ignored and never output.
- **Points at Wardenlens.** The entry is enabled, the protocol is `TCP`, **`NewInternalClient` equals one of this host's interface addresses (the section 11
  list) and `NewInternalPort` equals the port of `api.listen` or of `remote.proxy_listen`** (a wildcard listener matches any host address). Then
  `upnp_mapping_to_wardenlens` (warn). An enabled mapping to a host address on any other port is `upnp_mapping_to_host` (info). **Limits (R12):** from inside a
  Docker bridge container multicast does not reach the LAN and the published host port differs from the container port, so doctor reports `upnp_unknown`: run it
  on the host (or in `network_mode: host`) for this check. A UDP mapping, a static forward and an IPv6 pinhole are not seen.
- **Output.** Fixed finding ids and fixed text: no address, port, router name or mapping description (SEC-6).
- **Crates (SEC-8).** None: `tokio` `UdpSocket` (multicast TTL), `hyper` client and the hand-written scanner. A crate for XML or SSDP is not allowed without its own
  SEC-8 review. Tests: a fake gateway on loopback (SSDP answer and SOAP), the hostile corpora above (a billion-laughs document, a depth bomb, 129 entries, a
  `LOCATION` naming another host, a public source), each with a hang guard.
- **ADR 0014 row:** section 12.

**Manual external port scan (documented in #385, run by the owner).** From a network outside the LAN (for example a phone hotspot), scan every global
address of the host (`<public-ipv4>` and each global IPv6 address): all TCP ports (`nmap -Pn -p 1-65535 <address>`) and the common UDP ports. Pass: **no
Wardenlens port** (the primary port, the proxy port, 443, 8080, 8443) is open or filtered-open. A tailscaled UDP port may appear (U13, R3); it is not
Wardenlens's and is reported to the owner as such. Also read `tailscale serve status` and `tailscale funnel status`: only the one mapping, no funnel.

### 12. Rows for ADR 0014 (#345, not merged: it must carry these)

| purpose | minimum mode | peer classes | owner | enforcement |
|---|---|---|---|---|
| Tailscale coordination and DERP (tailscaled's own egress, **not through Wardenlens's choke point**) | `privacy`: the one named external dependency | n/a (not our connection) | the owner installs tailscaled | allowed by the owner ruling; `remote.access` is `NO_EGRESS_KEYS` |
| tailscaled LocalAPI status over a unix socket | `privacy` (local IPC) | none | cli `wiring/remote.rs` (#380) | not egress; fixed constants |
| inbound from the proxy listener (tailnet peer) | `privacy` | `TailnetProxy` | cli accept loop (#358) | peer table in section 3 |
| inbound from a direct `Cgnat`/`TailnetV6` source on a tailnet-bound listener | `privacy` | as above | #358 | peer table |
| inbound `Cgnat`/`TailnetV6` source on any other listener, and `Public` sources | `full` | | #358 | peer table |
| `tailscale funnel`, a port forward, a public reverse proxy, a `Public` or wildcard listener | `full` | | owner | `api.allow_public_bind` is a `MODE_GATED_KEYS` row at `full` (a wildcard over private addresses is allowed in every mode); funnel is detected, not prevented (section 1) |
| `wardenlens doctor` interface list | `privacy` | none (a local read) | cli | none |
| UPnP/IGD mapping query by `wardenlens doctor` (purpose `doctor/upnp`: SSDP multicast `239.255.255.250:1900` TTL 1 plus HTTP/SOAP to the gateway) | **every mode** (`privacy` and up): LAN only | `Private` and `LinkLocal` only (the gateway; a literal equal to the SSDP source, no DNS) | cli doctor (#386) | through the choke point's `Connector` with a vetted IP literal; opt-out `--no-upnp`; never run by `serve` |
| outbound to a camera at a `Cgnat` or `TailnetV6` address | every mode, **treated like a LAN camera** (ADR 0014 ruling of 2026-12-12) | the camera peer classes include `Cgnat` and `TailnetV6` | camera drivers | nothing in this ADR restricts it; ADR 0013's exclusion of the Tailscale ranges is for the staging restream upstream only, a different purpose |

Any other internet exposure needs `full`. **Where this ADR and ADR 0014 disagree, ADR 0014's inbound table wins, and this ADR's section 3 table is the
input it was given.** A comment on #345 carries these rows.

### 13. Dependencies (SEC-8)

**None.** The probe uses `hyper` (client, http1), `hyper-util` and `tokio` (`net`, `UnixStream`) and `serde_json`, all already in the cli; interface
enumeration reads `/proc` with `std`. `cargo deny` expectations: `Cargo.lock` unchanged, no new licence, no advisory. If a later task prefers an
interface crate (`if-addrs`, not in the tree) it needs its own SEC-8 review. No crate is installed for this ADR.

### 14. Downstream table

| task | takes from this ADR | status |
|---|---|---|
| **#373** core classifier | `TailnetV6` and `Public` classes (section 3), edges of both ranges and of the special-purpose list, IPv4-mapped rows, reference test for each, `check_bind` regression rows | planned; scope grows by `Public` |
| **#374** `[remote]` config | section 6 keys, `proxy_listen` loopback and distinct rule, `trusted_proxies` loopback refusal, `api.allow_public_bind`, the **corrected example comment** in `config.example.toml` | planned |
| **#375** bind refusal | tables and message of section 3 (static rows at config load), the wildcard verdict function of section 2 (pure, takes the interface list; applied at serve start by #381); `config.docker.toml` stays valid in the default mode | planned, no longer blocked |
| **#376** `RemoteState` | the five wire values and the pass-list mapping (section 10) | planned |
| **#377** health | `"remote"` field, unauthenticated | planned |
| **#378** exposure assess | the finding ids of section 11 | planned |
| **#379** doctor | section 11, `/proc` adapter, no crate; the interface list is shared with #381's wildcard judgement; the dial counter excludes the LAN gateway | planned, amended |
| **#380** probe | section 10, hyper over `UnixStream`, caps | planned |
| **#381** serve | refusal before bind, the wildcard judgement of section 2 and its 30 s reporting timer, probe start, warnings; **also the proxy listener** unless the new task below takes it | planned |
| **#382** classifier | rescoped: input `Arrival`, rows of section 4, `Tailscale-*` presence marker; no reliance on `X-Forwarded-For` for `TailnetProxy` | planned, rescoped |
| **#383** fake proxy test | the proxy sends the headers **and** a case with none (U1), both classed `Remote`; forged `X-Forwarded-For` straight to the primary listener is `Remote`; identity header without a token is `401` | planned |
| **#384** compose sidecar | decision 7; published address never `0.0.0.0`; no funnel entry; serve target port equals proxy port | planned, no longer blocked |
| **#385** guide | sections 9, 11 (manual scan), 8, neutral node name, host firewall hint, phone setup | planned |
| **#386** UPnP | section 11: bounds, the one read action, parsing limits, finding ids, hand-written, no crate; the ADR 0014 row | **planned again** (owner ruling Q4) |
| **#387** cert reload for `tailscale cert` | option A holds no tailnet certificate; ADR 0009 section 8.6 already reloads a replaced file | **not planned** |
| **#388** back-references | 0008 section 8, 0009 sections 5.3, 8.1, 8.7, 8.8 and risks 5, 9, 0014 inbound and mode tables (and the HSTS amendment of decision 1) | planned |
| **#389** owner verification | the measurements M1 to M14 | planned (`agent:human`) |
| **#358** inbound gate (epic #343) | the peer table, arrival kinds, `Public` source and `Public` local-address refusal below `full` | amended |
| **#295** TLS listener | no change; the cert reload of ADR 0009 section 8.6 stays | unchanged |
| **#329** compose and runbook (epic #343) | Docker wildcard per section 2 (unchanged config), staging not exposed (ADR 0013 section 2), ADR 0016 row 23 | amended |
| **#347** mode ceiling | `MODE_GATED_KEYS` row `api.allow_public_bind` (section 6) | amended |
| ADR 0008 core classifier (#406, merged) | extended by #382 | amended |
| **new: proxy listener and arrival** | accept loop starts `remote.proxy_listen`, tags the connection `TailnetProxy`, own throttle key, HSTS unconditional there | proposed ticket |
| **new: sensitive headers** | `Tailscale-User-*` and `Tailscale-App-Capabilities` in the sensitive set; never logged | proposed ticket |
| **new: measurements** | an `agent:human` ticket for M1 to M14, before #383 is accepted | proposed ticket |

## Consequences

Easier: no certificate or key for tailnet access; no public port; the class of a tailnet peer is a property of a listener, not a header; the LAN never
depends on tailscale. Harder: one more listener and key; a wildcard needs an interface read at start; a tailnet peer cannot use HTTP live; three
decisions rest on unmeasured facts (U3, U4 for video; the rest degrade safely).

**Residual risks**

- **R1** a local process may connect to the proxy listener and forge any header; it is classed `Remote` and must authenticate.
- **R2** serve pointed at the primary listener, tagged client: classed by the loopback address.
- **R3** tailscaled may open its own UDP mapping on the router (U13); the owner reads the router and the scan result.
- **R4** the node's name is published to Certificate Transparency (F4, U14); use a neutral name.
- **R5** Headscale direct bind: the weak host model and an unproven address assignment (U10).
- **R6** a tagged node never expires; stolen state is access until the node is removed.
- **R7** `up` does not prove the serve mapping.
- **R8** unauthenticated `remote` field.
- **R9** a container cannot see where the host publishes its port or the host's public addresses; the compose default, the source rule and the manual scan cover it.
- **R10** the shared tailnet login key (ruling Q2).
- **R11** a `Cgnat` address on an interface is counted as tailnet by the wildcard judgement.
- **R12** the UPnP check is blind inside a bridge container and to UDP, static and IPv6 mappings.

## Owner rulings of 2026-12-12 (answers to this ADR's questions)

| id | question | ruling (2026-12-12) | where |
|---|---|---|---|
| Q1 | wildcard below `full` and the Docker bridge | Verbatim: "I think the wording has got corrupted, the original idea was to listen to internal IP ranges and tailscale, except if the user has configured public address and direct visibility. So recommended configuration is internal IPs only and tailscale, but project must support old fashioned web page as well if someone wants that." Follow-up: "Yes, public needs full". Internal IPs and the tailnet in every mode; a public address, or a wildcard that covers one, is an explicit opt-in with TLS and needs `full`; a wildcard over only private or tailnet addresses is fine. Options A, B and C of the first draft are dropped. | sections 2, 3, 6 |
| Q2 | the throttle key behind serve | accept the shared proxy key | section 4, R10 |
| Q3 | direct `Cgnat` and `TailnetV6` sources | by arrival, as drafted | sections 3, 4 |
| Q4 | UPnP detection | **changed**: implement it in `wardenlens doctor`, any mode, LAN only, run only when doctor is run | section 11, 12; #386 planned |
| Q5 | documented default deployment | the sidecar is the default, the host install the alternative | section 7 |
| ADR 0014 consistency | a camera at a tailnet address | allowed in every mode, treated like a LAN camera | section 12 |

## Owner actions

Run M1 to M14 on the real host (section 15) and record pass or fail only. Choose the image digest and the node name.

## Measurements to run, and sources (section 15)

| id | what to observe (synthetic or the owner's own node; record pass/fail only) | decides |
|---|---|---|
| M1 | do `X-Forwarded-For`, `-Proto`, `-Host` reach the backend | a later amendment of ruling Q2 |
| M2 | `Host` as received; whether HSTS is added by serve | none (HSTS is unconditional on the proxy listener) |
| M3 | a `wss` upgrade through serve | **decision 1 fallback** |
| M4 | a long streamed response is flushed frame by frame | **decision 1 fallback** |
| M5 | h2 to the browser; h1 or h2c to the backend | none |
| M6 | a unix-socket proxy target | a future proof of the proxy |
| M7 | serve under userspace networking | decision 7, point 2 |
| M8 | the image's variables and a key read from a file | decision 7, point 5 |
| M9 | the LocalAPI path, request, `BackendState` strings, funnel state | section 10, 11 |
| M10 | the IPv6 range and that a node cannot pick its address | R5 |
| M11 | the policy example, default deny, `tests` | section 9 |
| M12 | `openssl s_client -groups X25519MLKEM768 -connect <host>:443` (OpenSSL 3.5 or newer): "Negotiated TLS1.3 group" | ADR 0016 row 23: **not observed** |
| M13 | the router's mapping table after tailscaled starts | R3 |
| M14 | Headscale: serve, `cert`; CT of serve certificates | section 8 |

Sources (read 2026-12-12 by the controller): K1 https://tailscale.com/kb/1312/serve; K2 https://tailscale.com/kb/1242/tailscale-serve;
K3 https://tailscale.com/kb/1153/enabling-https; K4 https://tailscale.com/kb/1080/cli; K5 https://tailscale.com/kb/1223/funnel;
K6 https://tailscale.com/kb/1015/100.x-addresses; K7 https://tailscale.com/docs/reference/kernel-vs-userspace-routers;
K8 https://tailscale.com/docs/features/access-control/auth-keys; K9 https://headscale.net/stable/about/features/ and https://github.com/juanfont/headscale.
