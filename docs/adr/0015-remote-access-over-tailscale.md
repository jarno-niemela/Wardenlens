# 0015. Remote access over Tailscale: no internet-visible port

- Status: proposed
- Date: 2026-12-12 (revised 2026-12-13 (round 2: the owner's rulings Q6 and Q7; round 3, round 4 and round 5: the controller's design decisions, marked "design decision" where used and never presented as owner rulings))
- Ticket: #372 (epic #371). Amended by #694 (2026-12-31): the follow-ups of round 5, marked "#694" where a rule changed.
- Amends: ADR 0004 section 9 (the bind rules: the mode ceiling, two new bind classes, `api.allow_public_bind`, the fate of `api.allow_cgnat_bind`; the
  health body gains the field `remote`), ADR 0008 section 8 (who is `Local` or `Remote`: the class of a tailnet peer is decided by the listener a
  connection arrived on, not by an address or a header), ADR 0009 sections 5.3, 8.1, 8.7 and 8.8 and open risks 5 and 9 (the proxy listener, the
  peer key behind `tailscale serve`, HSTS on the proxy listener, the answers ADR 0009 asked this ADR for), ADR 0014 sections 2.1, 2.2, 3, 4.6 and 6 (the one
  classifier and its two added classes, the tailnet and UPnP rows of the egress inventory, the `doctor_upnp` datagram arm, the inbound peer tables, the `api.allow_public_bind` config row; ADR 0014 carries them, section 12 here).
- Constrains: ADR 0014 (#345, merged as commit `613c2c0`, PR #689; this ADR was written against its branch commit `a53c4d8`, read on 2026-12-13). **ADR 0015 section 3 is authoritative for
  the tailnet, arrival and bind rows, and ADR 0014 carries them; `LinkLocal` is decided by ADR 0014 section 2.1 (section 12 here).** Also ADR 0013 section 2 (staging is
  not exposed) and ADR 0016 section 5 row 23 (the `tailscale serve` front end: not observed, section 15 M12).
- Number: **true when checked on 2026-12-13 against the local remote-tracking refs (no fetch that day)**: `origin/main` `docs/adr/` holds 0000 to 0013 and
  0016, no `origin/main` file is numbered 0014 or 0015; the only branch with a file numbered 0014 is `origin/docs/345-adr-0014-operating-modes` (spike #345),
  the only branch with a file numbered 0015 is this one (`origin/docs/372-adr-0015-tailscale`), and no `origin/spike/*` branch carries either. No clash.
  The first check was made on 2026-12-12.

Examples use `192.0.2.x`, `100.64.0.0/10` example addresses, `*.invalid`, `nvr.example.ts.net` and `owner@example.invalid` only (ARCH-7, SEC-6). No real
tailnet name, node key, auth key or address is written anywhere in this ADR.

**How the facts were obtained.** This author could not browse. The Tailscale and Headscale facts below were collected by the controller's web lookup on
**2026-12-12** and handed over in a file; each is cited as `[Kn]` with its URL (key in section 15) and "read 2026-12-12". **Anything the lookup did not
find is marked UNMEASURED and given an id `U1` to `U26`; each has a matching owner measurement `M1` to `M26` (section 15). The table of unmeasured facts
says, for each, whether a decision depends on it and what the fallback is.** Statements about Linux (a unix-socket `connect` needs write permission on the
socket file, `net.ipv4.ip_unprivileged_port_start`, source NAT, `route_localnet`, the byte order of the `/proc/net/route` gateway column, the column layout of `/proc/net/dev` and `/proc/net/tcp`, the kernel attribute `/sys/class/net/<if>/tun_flags`) and about IGD (for example that a SOAP fault arrives as an HTTP 500 answer) are the author's knowledge, not measured here; they are marked "(Linux)" or "(IGD)" where they are used.
Facts about this repository were read from `origin/main` at `428ee41` on 2026-12-12. `/proc/net/if_inet6` and `/proc/net/fib_trie` were read once on the
development host (read only, no value recorded) to confirm the formats in section 11; on 2026-12-13 the column counts of `/proc/net/route` (11) and
`/proc/net/ipv6_route` (10) and the existence of `/proc/sys/net/ipv4/ip_unprivileged_port_start` were read the same way; on 2026-12-13 also the header and the 17-field data lines of `/proc/net/dev`, the 17-field data lines of `/proc/net/tcp`, that the `Local:` table of `/proc/net/fib_trie` holds a `127.0.0.0/8` prefix entry (as every namespace does), and that `/sys/class/net` exists. **Nothing was installed, joined to
a tailnet, started or run against the live deployment, and no docker, port 8080, `/srv/wardenlens`, `/etc/wardenlens` or real camera was touched.** Owner
ruling of 2026-12-12: **no CI-only checks**: every check specified here (doctor checks, exposure detection) runs locally with `scripts/gate` or `wardenlens doctor`.

**Vocabulary (from ADR 0014 section 2.1, used unchanged).** One classifier: `config::bind::classify(IpAddr) -> BindClass`, extended by section 3 here with
`TailnetV6` and `Public`. Classes: `Loopback`, `Private`, `UniqueLocal`, `TailnetV6`, `Cgnat`, `LinkLocal`, `Unspecified`, `Public`, `Refused`. Two table-only
sets (not classes, not in code): **LAN** = `Private` + `UniqueLocal`; **TAILNET** = `Cgnat` + `TailnetV6`. The arrival input of a connection is `Direct` or
`TailnetProxy`. **`LinkLocal` (`169.254.0.0/16`, `fe80::/10`) is refused as a peer and as an egress target in every mode** (ADR 0014 section 2.1); the one
exception is the doctor's UPnP query to a link-local gateway (ADR 0014 row E16, section 11 here). The health probe (row E4) has none: it does not dial a link-local `api.listen`.

## Context

Epic #371: Tailscale is the recommended way to reach a Wardenlens instance remotely, with no internet-visible port. Owner rulings of 2026-11-29, reflected
exactly (quoted from the ticket):

| ruling | where this ADR reflects it |
|---|---|
| Tailscale is the recommended default for remote access. | Decision 1; `remote.access` is the one documented remote setting (section 6). |
| Remote access works without a single internet-visible port. | Sections 1, 2, 11: no listener is public, and no wildcard covers a public address, below `full` (owner ruling Q1, 2026-12-12: public needs `full`); serve, not funnel; the doctor and a manual scan check it. Residual R3 (tailscaled's own UDP port mapping, U13) is stated, not hidden. |
| Tailscale peers (100.64.0.0/10, fd7a:115c:a1e0::/48) are allowed in every operating mode, privacy included. Tailscale coordination and DERP are the one named external dependency in privacy. Any other internet exposure needs mode `full`. | Section 3 (table A: a tailnet peer, a connection on the proxy listener, is admitted in every mode), section 12 (the rows). **One interpretation, confirmed by the owner as ruling Q3 on 2026-12-12 ("by arrival"):** the ranges name tailnet peers, but an address in the ranges proves nothing by itself (ISP carrier-grade NAT shares 100.64.0.0/10; fd7a:115c:a1e0::/48 is not documented as a range, U10), so a peer is a "tailnet peer" because of the listener it arrived on. |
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


**UNMEASURED (not in the lookup).** The column "depended on" says whether a decision relies on the fact, and what happens if it is false. A "yes" is a
precondition of the owner's acceptance (#389), never a silent assumption.

| id | unmeasured | depended on? | measurement |
|---|---|---|---|
| U1 | whether serve adds `X-Forwarded-For`, `X-Forwarded-Proto` or `X-Forwarded-Host` (K1 and K2 document neither) | no: the class and the throttle key never read them on the proxy listener (decisions 4, 5) | M1 |
| U2 | how serve sets `Host` | no: HSTS on the proxy listener is unconditional, `Origin` is compared with `api.allowed_origins` (decision 1) | M2 |
| U3 | whether serve passes WebSocket upgrades | **yes**, for tailnet live video; fallback in decision 1 | M3 |
| U4 | whether serve flushes streamed bodies and does not buffer them | **yes**, same fallback | M4 |
| U5 | what serve speaks to the browser (h2?) and to the backend (h1 or h2c) | no: the proxy listener is HTTP/1.1 only (ADR 0008 section 4); an h2c backend would fail visibly | M5 |
| U6 | a unix-socket proxy target | no: the proof of the proxy by peer credentials (ADR 0009 risk 9) is therefore not available; it is the long-term fix of the local-process problem (R1, R15) | M6 |
| U7 | serve under TUN, and under userspace networking | **yes** for the sidecar (decision 7); fallback: serve on a host `tailscaled` (L3) | M7 |
| U8 | the Tailscale container image's environment variables (`TS_AUTHKEY`, `TS_STATE_DIR`, `TS_USERSPACE`, `TS_SERVE_CONFIG`), whether it reads a key from a file, and that the serve configuration is a file in its mount | no: #384 must cite the image's documentation; the static test forbids the key in `environment:` and `.env` whatever the mechanism | M8 |
| U9 | the LocalAPI: socket path, request shape, `BackendState` values, the `TailscaleIPs` list of the status, the serve and funnel configuration read | **yes**, only for the probe: a wrong string yields `unknown`, never a false `up` (decision 10); funnel unreadable is `funnel_unknown` | M9 |
| U10 | that `fd7a:115c:a1e0::/48` is a documented range (it appears only in examples in K4), and that a node cannot choose its own address (ADR 0009 section 5.3 asks this ADR to verify it) | **yes, for L5 only** (the Headscale direct bind and the full-address throttle key of direct tailnet sources, residual R5); not for the recommended setup, where no tailnet address is ever seen by Wardenlens (decision 4) | M10 |
| U11 | the tailnet policy syntax used in section 9, default-deny, the `funnel` nodeAttr name, policy `tests`, and the Headscale policy format | no: #385 validates the example against the documentation of the version in use; **the 443-only rule itself is a mandatory acceptance check (M11)** | M11 |
| U12 | whether serve's TLS front end offers `X25519MLKEM768` (ADR 0016 row 23) | no: recorded as "not observed" | M12 |
| U13 | whether tailscaled asks the router (UPnP or NAT-PMP) for a mapping of its own UDP port | no: the "no Wardenlens port" criterion holds either way; residual R3 | M13 |
| U14 | whether serve-provisioned certificates publish names to Certificate Transparency like `cert` does (F4 says only for devices where `cert` is run) | no: assume yes (residual R4) | M14 |
| U15 | **whether, under userspace networking, tailscaled's netstack forwards an inbound tailnet TCP connection to any port of the node's tailnet address to `127.0.0.1:<same port>`** (then a tailnet peer would look local, get plain HTTP, pass ADR 0009's `insecure_transport` check and share the loopback throttle key); **and, under TUN, that a tailnet peer arrives on `tailscale0` with its own tailnet source address (never a loopback one) and that a packet from `tailscale0` to a loopback destination is not delivered** (Linux for the second half; neither half measured) | **yes**: under TUN the whole table S model assumes the first; under userspace the defences of section 4 are written for the worst case and hold either way | M15 |
| U16 | how userspace networking is detected from inside the namespace: **tailscaled's TUN is an interface with `/sys/class/net/<name>/tun_flags` (the kernel attribute of a TUN or TAP device; detection by type, so a custom `tailscaled --tun=<name>` is recognised) that counts only if the namespace holds one of tailscaled's own `TailscaleIPs`** (section 4 point 3, #694), because every tun or tap device (OpenVPN, libvirt, ZeroTier) has `tun_flags`, and another VPN (NetBird, wireguard-go, a second tailscaled) can carry a `100.64.0.0/10` address on one; that tailscaled gives its TUN its own addresses, and which states have none (`NeedsLogin`, starting); and that **a stopped tailscaled removes its TUN interface** (why a `Stopped` state lowers the severity) | **yes, for severity only**: `remote_userspace_hazard`, `remote_userspace_netns`, `remote_acl_unverified` and the warned state; a false detection never changes admission | M16 |
| U17 | whether funnel traffic reaches the proxy listener at all like any tailnet request, whether its requests carry a marker the proxy listener could refuse at once (a header, or a distinct source), and whether serve pools backend connections across clients | no: without it funnel is prevented by the policy and detected, never refused by Wardenlens (decision 1) | M17 |
| U18 | the size of the status answer on a large tailnet (the 1 MiB cap may be exceeded) and whether a narrower LocalAPI endpoint exists | no: over the cap the state is `unknown` (section 10), never `up` | M18 |
| U19 | the SOAP fault code that ends the port-mapping table: IGD names `713` (`SpecifiedArrayIndexInvalid`) for an index past the end; which code a given router answers is not known (some answer `714`) | no: any other fault stops the loop and the result is `upnp_unknown`, never clean (section 11) | M19 |
| U20 | whether the LocalAPI exposes this node's packet filter so that doctor can check "443 only" | no: if not, the check is `remote_acl_unverified` and the owner's M11 is the control | M20 |
| U21 | that TUN mode in a container needs `/dev/net/tun` and `NET_ADMIN` on the tailscale service, and nothing more | **yes** for the default sidecar: a wrong set makes the container fail to start, visibly, and the documented fallback is userspace (section 4); #384 must cite the image's documentation and its static test pins the exact set | M21 |
| U22 | that traffic admitted by serve has been authenticated by WireGuard and filtered by the tailnet policy (so the 443 rule applies to serve), **and that the peer-to-node leg is encrypted on the wire** (R13 relies on it) | no for admission: **a tailnet peer still has to log in** (the login or token is the only credential, decision 5), so a false U22 weakens a defence in depth, not authentication; yes for the claims in the ACL section and R13 | M22 |
| U23 | the CLI: `tailscale serve status`, `tailscale funnel status` and the interactive `tailscale up` login URL | no: only the manual checks of section 11 and the fallback of decision 7 point 5 name them | M23 |
| U24 | that DERP can relay tailnet traffic between peers (so a tailnet client may travel over the internet) | no: it is the reason a tailnet peer is `Remote` (decision 4), which would hold anyway: the ruling pairs `Remote` with fMP4 over wss | M24 |
| U25 | the LocalAPI's authorisation model, and what a mutation can do (repoint serve, log the node out, change routes) | no: wardenlens only sends `GET`; the risk of a compromised wardenlens with the socket is residual R14 | M25 |
| U26 | that a compose service with a profile and `network_mode: host` runs beside the sidecar and reaches the LAN by multicast (Docker, not run here) | no: if it does not, the command fails visibly or reports `upnp_unknown`, never clean | M26 |

## Options

**Item 1, the integration shape.**

| | A. `tailscale serve` to a loopback listener | B. Wardenlens binds the tailnet address, `tailscale cert` files, rustls with reload | C. `tailscale serve` as TLS-terminated raw TCP |
|---|---|---|---|
| TLS key material | none in Wardenlens | key and certificate files readable by the service (ADR 0009 section 8.3), renewed every 90 days by the operator (F4) | none |
| What Wardenlens sees | a loopback peer | the real tailnet address, but a Linux host accepts packets for any local address on any interface (Linux, not measured here), so a LAN host that routes to the tailnet address can arrive with a forged source in the range (ADR 0009 risk 9) | a loopback peer |
| Proxy behaviour to depend on | U1 to U5 | none | whether serve offers this mode: not in the lookup |
| Interface not up at start | no effect | a bind to an address that does not exist yet fails or races the boot | no effect |
| Headscale | serve and `cert` unsupported or unlisted (F10) | `cert` unlisted; own certificate | unknown |
| Post-quantum key exchange | not ours, U12 | ours (ADR 0016), measured | not ours |

**Item 2, the wildcard and the Docker bridge.** Settled by the owner's ruling Q1 of 2026-12-12 (section 2); the options A, B and C of the first draft are dropped.

**Item 7, deployment.** H: `tailscaled` as a host package; S: a Docker sidecar sharing the network namespace. Within S: TUN (chosen, owner ruling Q6) or userspace networking (documented fallback).

**Considered alternatives for the other items (one line each; the reasons are in the section named).**

- **Item 3, bind rules.** (a) Keep ADR 0004 section 9 as it is and refuse only `Refused`: rejected, a public listener below `full` contradicts the ruling "public needs full" (Q1). (b) Refuse every literal wildcard below `full`: rejected, it breaks the Docker bridge (Q1); the wildcard is judged by what it covers (section 2).
- **Item 4, peer handling.** (a) Class a tailnet peer by its `100.64.0.0/10` address: rejected, ISP carrier-grade NAT shares the range (F6). (b) `tailscale whois` per connection: rejected, it is not a property of a socket, needs the LocalAPI on the accept path and is U9. (c) Trust `X-Forwarded-For` from loopback: rejected, U1 and a local process forges it (#406). Chosen: arrival (Q3).
- **Item 5, identity headers.** (a) Map `Tailscale-User-Login` to a principal when it comes from the proxy listener: rejected, absent for tagged devices and funnel (F1) and forgeable by any local process on a host install. (b) Use it only for logging: rejected, it is the owner's e-mail address in a log. Chosen: ignored and never logged.
- **Item 6, config.** (a) One key per tailscale option (`remote.tailscale_*`): rejected, one setting `remote.access` and the keys section 6 lists are enough (CHG-3). (b) Auto-detect tailscaled and enable the proxy listener when it answers: rejected, a listener must be an explicit choice. (c) Make `api.listen` a list that includes the proxy: rejected, the proxy listener has a different class rule and its own key.
- **Item 8, coordination server.** (a) Headscale as a first-class path with serve: rejected, serve and `cert` support is unlisted (F10). (b) Embed `tsnet`: out of scope. (c) Do not support Headscale: rejected, the owner may want no Tailscale Inc dependency. Chosen: the direct tailnet bind L5.
- **Item 11, exposure detection.** (a) A what-is-my-IP or STUN check: rejected, doctor makes no internet connection. (b) Only the manual scan: rejected, the UPnP check is cheap and LAN only (Q4). (c) An XML or SSDP crate: rejected, a hand-written bounded scanner avoids a SEC-8 review of a parser that reads hostile router answers.

## Decision

### 1. Integration shape: `tailscale serve` to a dedicated loopback listener (option A)

**Chosen: A.** Reasons: Wardenlens holds no tailnet certificate or key (no 90-day renewal, F4); a request arriving through serve is accepted by
`tailscaled`, and Wardenlens never sees a raw tailnet source address, so the forged-source problem of ADR 0009 risk 9 does not arise in the recommended
setup (whether the tailnet policy also filters that traffic is U22: **admission does not rely on it, every request still needs the login or the token**);
and the tailnet interface need not exist when Wardenlens starts. Option B is **not offered for Tailscale**; it survives only as the Headscale fallback of
section 8, which uses the existing TLS listener and certificate recipe of ADR 0009. Option C is kept as the named fallback if M3 or M4 fail (it may not exist; M3 and M4 decide).
**Staging (`:8443`, ADR 0013) has no serve mapping**: the serve configuration written by #384 has exactly one handler (443 to the proxy port), so a
tailnet peer cannot reach staging, and the manual scan of section 11 lists 8443.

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
  **Decision 1 relies on that entry, so `remote.access = "tailscale"` is refused at config load without an `https://` entry in `api.allowed_origins`** (section 6, error `RemoteNeedsHttpsOrigin`): the failure is visible at start, not a login that silently works over plain HTTP.
- **Streaming and upgrades (U3, U4).** Tailnet live video is `wss` (decision 4) and needs serve to pass the HTTP/1.1 upgrade and to flush each
  binary message. **U3 and U4 are the unmeasured facts a decision depends on** (with U7 and U9 in their own places, see the table); M3 and M4 are therefore a
  precondition of the owner's acceptance (#389). If either fails: (1) try option C (raw TCP forward of the TLS-terminated stream; unmeasured, needs M3 and M4 again), then
  (2) the Headscale-style direct bind of section 8 on the tailnet address with the owner's own certificate. Nothing else in this ADR changes.
- **Browser and backend protocol (U5).** The proxy listener is plain HTTP/1.1 only (ADR 0008 section 4: the loopback plain listener stays `http1_only`, no
  h2c). The browser leg may be h2 or h1; WebSocket is a separate HTTP/1.1 connection or RFC 8441, neither of which Wardenlens depends on.
- **`tailscale funnel` is internet exposure** (F5): it needs the mode `full`. Wardenlens cannot configure or prevent it (it is tailscaled's configuration), so there are three controls: the tailnet policy (no `funnel` nodeAttr, section 9); detection by the probe and by doctor (the funnel-state read of section 10, U9); and, **as a design decision (not an owner ruling), enforcement on a positive reading**. This is the owner's "any other internet exposure needs `full`", enforced where Wardenlens can:
  - **The funnel flag** the probe keeps is `true`, `false` or `unknown`. **It is `true` when any funnel-enabled handler, at any path, targets the `remote.proxy_listen` port** (a config with `/` to the proxy port and `/raw` to `api.listen` sets it); a serve configuration whose shape cannot be read or that has an unknown field is `unknown`; one that holds a handler target of an unrecognised form or on another host (section 10) is `unknown` unless some handler already sets it `true`. **A second, independent output**, "funnel aims at another Wardenlens port" (`yes`, `no` or `unknown`), drives the finding below; neither output can hide the other.
  - **Below `full`, while the flag is `true`**: (i) new connections on the proxy listener are refused at accept (table A); (ii) **every request on an already open `TailnetProxy` connection is refused with a fixed `403 {"error":"funnel_refused"}`** (checked per request, so a kept-alive connection admitted earlier cannot go on serving internet clients; whether serve pools backend connections across clients is part of U17); (iii) **when the flag flips to `true`, every open `TailnetProxy` connection is aborted through `ConnectionControl`** (GOAWAY, then a hard close; an upgraded WebSocket included), the same mechanism as ADR 0014 section 3's lowered-mode rule. One `warn` line per change; the doctor finding is `funnel_enabled`.
  - **It fails closed on a positive reading only**: `unknown` (U9 unreadable) keeps admitting, because remote access must not depend on an unmeasured read. In `full` funnel is admitted (it still needs the login).
  - **Funnel to another Wardenlens port (the second output).** When the serve configuration is readable (U9) and **any** funnel-enabled handler targets a Wardenlens listener port on this node other than the proxy listener (the primary `api.listen`, the LAN TLS port; on a loopback address or on the node's own LAN or bridge address, section 10), funnel clients would arrive `Direct` from a `Loopback` or `Private` source with no `Tailscale-User-*` headers (F1), and on a host as `Local`. This path is detected, not blocked: doctor finding `funnel_target_not_proxy` at **error** level below `full` (info in `full`), one `error` log line from `serve` per change, and the remote state is warned (the wire value is unchanged); it is raised **even when the flag is also `true`**. **A funnel handler on a port of this node that is not a Wardenlens listener's (for example staging on `:8443`, ADR 0013) is the finding `funnel_other_port` (warn)**: internet reachability of a service this ADR does not own; admission is unchanged. **Residuals R2 and R17**: when the serve configuration is unreadable this path is not seen, and the policy (no `funnel` attribute) is the control.
  - **The window (R17).** A funnel request is expected to arrive on the proxy listener like any tailnet request; this expectation is U17, not measured. From the moment funnel is turned on until the next probe tick (at most 15 s) its requests are admitted; after the tick new requests are refused and open connections aborted. Whether funnel requests carry a marker the proxy listener could refuse at once is also U17 (M17); the open window is the reason to measure it.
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
| L3 host `tailscaled` (host service or `network_mode: host`) | `127.0.0.1:P` plain, or a specific LAN address with TLS | **`127.0.0.1:444` by default (a privileged port, R-B)**, plain, `remote.access = "tailscale"`; serve target `http://127.0.0.1:444` (F3) | any |
| **L4 Docker sidecar (decision 7, the default; TUN)** | `0.0.0.0:P` inside the container with TLS and `allow_unspecified_bind`, **judged below**, or loopback only | `127.0.0.1:Q` inside the shared network namespace, `Q` unprivileged (for example 8081) with `remote.allow_unprivileged_proxy_port = true` (the namespace holds only wardenlens and tailscale) | any |
| L5 Headscale without serve (section 8) | the tailnet address `:P`, TLS, `api.allow_cgnat_bind = true` | none | any |
| **L6 public web page** (old-fashioned) | a `Public` address, or a wildcard covering one, `:P`, TLS, `allow_public_bind = true` (and `allow_unspecified_bind` for a wildcard), `allowed_origins` of the public name | optional | **`full` only** |

`remote.proxy_listen` is a loopback address (checked as a loopback class, any mode), plain HTTP, never TLS, and **never the same port as any `api.listen`
that covers it**: the same address and port, or a wildcard `0.0.0.0:P` or `[::]:P` on the same port (a wildcard covers loopback), is refused **at config load, exit 2**, error
`ProxyListenConflictsApiListen`, instead of an `EADDRINUSE` at bind. A request that arrives on it is **by definition a tailnet request** (decision 4). It is the one change that
makes the class independent of U1. **A local process can also connect to it** (R1): that process is classed `Remote` (the fail-safe class) and must still authenticate. **The statement of
the first draft, "a local process gains nothing", is withdrawn:** a local process can also *occupy* the port while Wardenlens is down, and serve would then deliver tailnet users to it under a valid certificate (R15, decision 7).

**How a wildcard is judged (the exact rule).** A wildcard is `0.0.0.0`, `::` or `::ffff:0.0.0.0`; **its own class is `Unspecified`**. The set it **covers** is every address of every
interface in the process's own network namespace: `0.0.0.0` and `::ffff:0.0.0.0` cover the IPv4 addresses only (an IPv4-mapped wildcard on an `AF_INET6` socket accepts IPv4
connections only: Linux, not measured); `::` covers both families when `IPV6_V6ONLY` is off (the Linux default) and only the IPv6 addresses when it is on, and **the task sets the
option explicitly and tests both**. The set comes from the interface list of section 11 (`/proc/net/if_inet6` and `/proc/net/fib_trie`, no crate).
Each covered address is classed by the one classifier. **A pass-list, not a list of refusals:** the classes that may be covered are `Loopback`, `Private`, `UniqueLocal`, `LinkLocal`, `Cgnat`
and `TailnetV6` (the **pass set**); `Public` is judged separately; **every other class (`Refused`, `Unspecified`, and any class added later) is refused.** Verdict, a pure function in core that
takes the list as an argument (core does no I/O); **rows are evaluated in order and a refusal wins; the first refusing row decides the error**:

| # | covered set | below `full` | `full` |
|---|---|---|---|
| 1 | the list could not be read, exceeded its cap, **is empty**, or contains a **prefix local route that spans classes** (below) | **refused**, error `WildcardUnjudged` (fail closed: use a specific address) | refused unless `allow_public_bind` is also set (the owner accepts an unjudged wildcard) |
| 2 | at least one covered address of a class outside the pass set that is not `Public`: **`Refused`** (6to4 `2002::/16`, Teredo, AMT, documentation, the internet-reachable special-purpose blocks) or `Unspecified` | **refused**, error `WildcardCoversRefused` | **refused** (never relaxed) |
| 3 | at least one `Public` covered address | **refused**, error `WildcardCoversPublic` | needs `allow_public_bind` as well as `allow_unspecified_bind`, and TLS; without the key, error `BindNeedsKey` naming `api.allow_public_bind` |
| 4 | only pass-set classes | **accepted**, needs `allow_unspecified_bind`, TLS (a wildcard is never loopback) and non-empty `allowed_origins` (ADR 0009 section 8.2) | same |

**Prefix local routes (design decisions, rounds 4 and 5; amended by #694).** The IPv4 covered set is read from the `Local:` section of `/proc/net/fib_trie`, and **only entries of type `LOCAL` count, whatever their scope**: a leaf line `|-- <address>` is followed by one or more suffix lines `/<len> <scope> <type>`, **each suffix line is judged on its own**, and each one of type `LOCAL` gives the prefix `<address>/<len>` (a parser that stops at the first suffix line, or that wants scope `host`, misses a local range and accepts the wildcard); entries of any other type (`UNICAST`, `BROADCAST`, and so on) and the `+--` trie-node lines are **ignored**. Reason: with the default `ip rule` set the kernel shares one trie between the local and main tables, so the `Local:` section also prints main-table routes (observed on the development host on 2026-12-13: a `/0 universe UNICAST` default route, a `/16 link UNICAST` subnet and `/32 link BROADCAST` entries sit next to the `/8 host LOCAL` one; no value recorded), and a parser that took every prefix would meet `0.0.0.0/0`, a prefix that spans classes, and refuse every wildcard on a plain Docker bridge without tailscaled. A `LOCAL` prefix **counts as its class when the whole prefix lies in one class**, that is when no boundary of the classifier's range table falls inside it: `127.0.0.0/8` is `Loopback`; a prefix wholly inside `Public` feeds row 3 and one wholly inside `Refused` feeds row 2. **Only a `LOCAL` prefix that spans classes is unjudgeable** (row 1). Required rows (#375 for the pure function, #381 for serve): **a real-shaped merged-trie `Local:` section** (the lines `0.0.0.0/0 universe UNICAST`, `/16 link UNICAST`, `/32 link BROADCAST` and `+--` node lines, plus `127.0.0.0/8 host LOCAL`, a private `/32` and a tailnet `/32`) is **accepted**; a `Public` `LOCAL` prefix gives row 3; a `Refused` one gives row 2; **a leaf with two suffix lines (`/8 universe UNICAST`, then `/8 host LOCAL`) counts the second; a `/24 link LOCAL` prefix counts like a `host` one**; a spanning `LOCAL` prefix (for example `0.0.0.0/1`) gives `WildcardUnjudged`; a lone `0.0.0.0/0 universe UNICAST` line is ignored. **IPv6:** the covered set comes from `/proc/net/if_inet6` (addresses with names); **IPv6 prefix local routes (`local`-type entries of `/proc/net/ipv6_route`) are not read**, because their flag encoding was not measured; the cost is that a wildcard may be accepted although a hidden IPv6 prefix covers a public range, which is reporting only since table L refuses each connection to such an address (R18). **`docs/config.docker.toml` re-checked: a bridge container's merged-trie `Local:` section holds `127.0.0.0/8`, its own private address and, under TUN, the tailnet addresses as `host LOCAL` entries, all in the pass set, so `0.0.0.0:8080` with `allow_unspecified_bind = true` is still accepted below `full`** (a #375 test over that synthetic real-shaped table).

`Cgnat` and `TailnetV6` are in the pass set: an ISP carrier-grade NAT address on an interface of the host would be judged the same (residual R11; the doctor
reports `cgnat_bind` for a listener on one, not for a wildcard). **Accepting a wildcard that covers `tailscale0` does not admit tailnet peers directly**: the listener's class is `Unspecified`,
so a direct `Cgnat` or `TailnetV6` source on it is refused below `full` (section 3, source table). That is decided here on purpose, not by the local address: the recommended tailnet path is serve, the direct tailnet bind is an
explicit statement (`allow_cgnat_bind`, Headscale), and a wildcard that also covers `tailscale0` must not silently open a second, direct path with a TLS certificate meant for the LAN. A deployment that wants direct tailnet access binds the tailnet address (L5) or runs in `full`.

**When the judgement is made, and what happens when an address appears later.** (1) **At serve start, before any bind** (exit 2, the port stays free): config
load cannot do it because it reads no interface, so config load applies the static rows of section 3 and `wardenlens serve` applies the wildcard rows. (2) **On
every accepted connection, by the connection's own local (destination) address** (the accept loop reads it from the socket, no I/O): **the same pass-list applies to that
address** (table L of section 3): a local address of class `Public` is closed unread below `full` (in `full`, only with `allow_public_bind`), and **a local address of class `Refused` or `Unspecified` is closed unread in every mode**; only the
pass set is admitted without objection. That enforces the rule at once when an address appears after start (a global IPv6 address from router advertisement, a hot-plugged interface), with no timer in
the safety path. (3) A timer (30 s, a `/proc` read, no netlink) re-runs the judgement for **reporting only**: on the first change to "covers an address outside the pass set" it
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
`wardenlens config check` and `wardenlens doctor`. (6) **An explicit `live.tailnet_networks` that loaded before now needs both default prefixes** (`100.64.0.0/10` and `fd7a:115c:a1e0::/48`), or config load refuses it with `TailnetNetworksIncomplete` (section 6); an unset key is unaffected. (7) The owner migrates the live deployment **before** any build with these rules is deployed to it
(#375 security note, #389).

### 3. Bind rules (amends ADR 0004 section 9) and the one table

The classifier (core, `bind.rs`) gains two classes carved out of today's:

- **`TailnetV6`**: `fd7a:115c:a1e0::/48`, carved out of `UniqueLocal` (tested first, as ADR 0008 section 8 already does for the client list).
- **`Public`**: a global unicast address carved out of `Refused`, **built the same way for both families: inside the global unicast space and outside every entry of the IANA
  special-purpose registry, whether or not that entry is reachable from the internet** (a pass-list: anything not provably global stays `Refused`). v4: everything outside
  the registry (at least `0/8`, `10/8`, `100.64/10`, `127/8`, `169.254/16`, `172.16/12`, `192.0.0/24`, `192.0.2/24`, `192.31.196/24`, `192.52.193/24`, `192.88.99/24`, `192.168/16`,
  `192.175.48/24`, `198.18/15`, `198.51.100/24`, `203.0.113/24`, `224/4`, `240/4`; the task copies the registry and dates it; this list is the author's knowledge, not fetched).
  v6: `2000::/3` minus `2001::/23` (Teredo, benchmarking, AMT `2001:3::/32` and the others inside it), `2001:db8::/32`, `2002::/16` (6to4), `2620:4f:8000::/48` and `3fff::/20`.
  **The registry blocks that are reachable from the internet (`192.31.196/24`, `192.52.193/24`, `192.175.48/24`, `2001:3::/32`, `2002::/16`, `2620:4f:8000::/48`) are `Refused`, not `Public`**
  (this agrees with ADR 0014 section 2.1, which defers the list to this section). The embedded-IPv4 forms the module refuses today (6to4, Teredo, NAT64 and IPv4-compatible) stay `Refused`, and
  `::ffff:a.b.c.d` is classed by its IPv4 form as today. A documentation address is never `Public`.

**Bind classes accepted per mode.** `T` = TLS required (ADR 0009 section 8.1, unchanged and layered under this table: a bind passes both). "needs `k`"
= the explicit key.

| bind class (`api.listen`) | `privacy` | `agents` | `backup` | `full` |
|---|---|---|---|---|
| `Loopback` | yes, plain allowed | yes | yes | yes |
| `Private`, `UniqueLocal` | yes, T | yes, T | yes, T | yes, T |
| `LinkLocal` | yes, T (ADR 0004 section 9 unchanged; **that listener admits no link-local peer** because a `LinkLocal` source is refused in every mode, the host's own connection to it included, so `wardenlens health` reports `health_unreachable_link_local` without dialling (ADR 0014 row E4, #353); ADR 0008's default `live.local_networks` link-local entries become unreachable: cosmetic, ADR 0014 section 2.1) | same | same | same |
| `Cgnat`, `TailnetV6` | yes, T, needs `allow_cgnat_bind` | same | same | same |
| `Unspecified` (wildcard) | the pass-list verdict of section 2: accepted only if every covered address is in the pass set; needs `allow_unspecified_bind`, T, non-empty `allowed_origins`; **refused if it covers a `Public` or `Refused` address or the list is unreadable** | same | same | rows 1 to 4 of section 2: never with `Refused`; with `Public` also needs `allow_public_bind` |
| `Public` | **refused** | refused | refused | needs `allow_public_bind`, T (the supported public web page, L6) |
| `Refused` (documentation, multicast, reserved, embedded-IPv4 forms, 6to4 and the internet-reachable registry blocks) | refused | refused | refused | **refused** |
| `remote.proxy_listen` | loopback only, plain, needs `remote.access = "tailscale"`, in every mode; port rules of section 6 | same | same | same |

`full` permits a public listener, or a wildcard that covers a public address, **only with its explicit key and TLS**; it never relaxes TLS, never admits `Refused`, and never turns on by
itself. **Fate of `api.allow_cgnat_bind`: kept, unchanged in meaning, not implied by `remote.access`.** The Tailscale path needs no tailnet bind at all.
The key now also covers `TailnetV6` (a bind that used to pass as `UniqueLocal` without it now needs the key: a one-line regression noted in the migration).
It stays ungated by mode **on the basis of the owner's ruling of 2026-11-29 (3), as carried by ADR 0014 section 3 and its config table**: Tailscale peers are allowed in every mode, and
the key is the owner's explicit statement that the bound address belongs to a VPN, which only the Headscale fallback needs; an ISP carrier-grade NAT address bound with it is reachable
by the ISP's other subscribers, which the doctor says (section 11, `cgnat_bind`). (The first draft cited the question Q3 for this; Q3 is about arrival, not about the key.)

**Refusal message (exact format, no address, ERR-5, ERR-6).** One typed variant, `BindNeedsMode { key, class, needed, current }`, rendered as

```
api.listen needs mode full (current: privacy): a public listen address is internet exposure. Use Tailscale instead: set remote.access = "tailscale" and listen on loopback or a LAN address
api.listen needs mode full (current: agents): a wildcard listen address that covers a public address is internet exposure. Use Tailscale instead: set remote.access = "tailscale" and listen on loopback or a LAN address
```

`class` is the fixed text `public` or `wildcard that covers a public`; `current` is the effective mode (#357). The first sentence has the shape of #347's
`NeedsMode` message so one test pattern covers both. The public-address refusal is at config load; the wildcard refusal is at serve start (section 2); both
come **before** any bind (exit 2, the port stays free, #381). Further typed variants, each with its own test (P6), all without an address and each naming its cause (ERR-6):
`WildcardUnjudged` reads `api.listen is a wildcard and the host's interface addresses could not be judged (cause: unreadable, over_cap, empty or spanning_prefix): listen on a specific private address` (cause-neutral text, and one fixed `cause` field per cause in the variant, so a test can tell them apart);
`WildcardCoversRefused` reads `api.listen is a wildcard and an address of this host is in a refused range: listen on a specific private address`;
`BindNeedsKey` (in `full`, a public address or a wildcard covering one without the key) reads `api.listen needs api.allow_public_bind`, naming the key.

**Peers admitted per mode (the inbound table for #358, and for ADR 0014).** **ADR 0015 section 3 is authoritative for these rows and ADR 0014 section 3 carries them.**
A connection has four inputs, all taken from the socket before any byte is read, none from a header: the **arrival** (`Direct`, or `TailnetProxy` when it came in on
`remote.proxy_listen`), the **source class** (`classify` of the peer address), the **listener's own class** (the class of the configured bind; **a wildcard is `Unspecified`**) and the
**local-address class** (`classify` of the connection's own destination address). **Precedence: the tables decide everything, and a refusal wins.** Table A is read first; for `Direct` a connection is admitted
**only if table S admits it and table L admits it**; a class that no row names is refused (every table below names all nine classes, so none can fall between rows; a test enumerates the full
product, TEST-9). Live class = ADR 0008's `Local` or `Remote`.

**Table A, arrival** (the one table that reads a process state, the last funnel reading of the probe; refusal wins between rows).

| arrival | `privacy` | `agents` | `backup` | `full` | live class |
|---|---|---|---|---|---|
| `TailnetProxy`, **source class `Loopback`**, funnel not known to be on (a connection on `remote.proxy_listen`, whatever its headers; the listener is loopback by construction, so tables S and L are not consulted) | **admit** | **admit** | **admit** | **admit** | **`Remote`** (ruling: tailnet peers in every mode) |
| `TailnetProxy`, **any source class other than `Loopback`** (a bind of `127.0.0.1` receives only loopback sources unless the kernel is misconfigured, for example `route_localnet`; this row is defence in depth) | refuse | refuse | refuse | refuse | n/a |
| `TailnetProxy`, source `Loopback`, **the probe's funnel flag is `true`** (design decision, section 1; checked at accept **and on every request**, and an open connection is aborted when the flag flips; `unknown` and `false` do not count) | refuse | refuse | refuse | admit | `Remote` |
| `Direct` | table S and table L | | | | |

**Table S, `Direct`, by source class.**

| source class | `privacy` | `agents` | `backup` | `full` | live class |
|---|---|---|---|---|---|
| `Loopback` | admit | admit | admit | admit | `Local` if in `live.local_networks` (ADR 0008; the default list holds loopback), else `Remote` (see the fallback rule of section 4) |
| `Private`, `UniqueLocal` | admit | admit | admit | admit | `Local` if in `live.local_networks`, else `Remote` |
| `LinkLocal` | **refuse** | refuse | refuse | **refuse** | n/a (decided by ADR 0014 section 2.1: refused as a peer in every mode; a self-connection to a link-local `api.listen` has such a source and gets no row of its own) |
| `Cgnat`, `TailnetV6`, **listener class `Cgnat` or `TailnetV6`** (the Headscale bind, section 8) | admit | admit | admit | admit | `Remote` |
| `Cgnat`, `TailnetV6`, **any other listener class, a wildcard (`Unspecified`) included** (ruling Q3) | refuse | refuse | refuse | admit | `Remote` |
| `Public` (a router port forward that reaches a private bind, see below) | refuse | refuse | refuse | admit | `Remote` |
| `Unspecified`, `Refused` | refuse | refuse | refuse | refuse | n/a |

**Table L, `Direct`, by the connection's own local (destination) address class.**

| local-address class | `privacy` | `agents` | `backup` | `full` |
|---|---|---|---|---|
| `Loopback`, `Private`, `UniqueLocal`, `LinkLocal`, `Cgnat`, `TailnetV6` (the pass set; the bind rules already judged the listener) | no objection | no objection | no objection | no objection |
| `Public` (an address that appeared after a wildcard bind, section 2) | refuse | refuse | refuse | admit **only if `api.allow_public_bind`**, else refuse |
| `Unspecified`, `Refused` | refuse | refuse | refuse | refuse |

A refused peer is closed before any TLS or HTTP byte is read (#358). Worked cases, all of which are required table rows (section 14): a LAN peer (`Private`) to a `Public` local address
on a wildcard: refused (table L), even though table S admits it; a tailnet peer on TUN to `100.x:P` on a wildcard `0.0.0.0:P`: refused below `full` (table S: listener class `Unspecified`); a `Private` peer to a 6to4 local address covered by a wildcard: refused in every mode (table L);
in `full`, a `Public` local address on a wildcard without `allow_public_bind`: refused (table L).
The `Public` source row is the defence that matters most for item 11, **qualified: a router port forward does not reach Wardenlens below `full` when the router keeps the internet client's
source address, because the source is then `Public`. A router that source-NATs or masquerades the forwarded connection (some routers do, and a hairpin or a reverse proxy does) delivers
it from a `Private` address, and table S admits it** (IGD and router behaviour, not measured here). The controls are therefore not the source rule alone: the UPnP check of section 11 reports the forward
itself, the manual external port scan of section 11 is the proof, and no mapping should be created by hand. The inbound gate counts refusals and logs one rate-limited line without an address (#358, #381).

**A `Public` source on a private bind in `full` is admitted without `api.allow_public_bind` (design decision, round 3).** That key is about the bind and the local address (table L), not about who may connect; the owner's ruling is that `full` allows the old-style public page and inbound internet peers (ADR 0014, mode `full`), and TLS is still required off loopback. So `api.allow_public_bind` is the gated key for a public *listener*, never for a public *client*.

**Rule F, the forwarded client of a trusted proxy (design decision, rounds 3 and 4; resolves the cross-ADR question of ADR 0014's clause "its forwarded client address is classified by the same tables").** For a `Direct` connection from a peer in `api.trusted_proxies` (a LAN reverse proxy), tables S and L judged only the proxy. **Below `full`, a request whose forwarded client address (ADR 0008 section 8) classes as `Public`, `Cgnat` or `TailnetV6` (a bare tailnet address) is refused after the headers are read with `403 {"error":"forwarded_client_refused"}`** (a fixed code and text, no address); so is a forwarded `LinkLocal`, `Unspecified` or `Refused` client **in every mode**. In `full`, a forwarded `Public`, `Cgnat` or `TailnetV6` client is admitted (it is `Remote`). The rule is table S applied to the forwarded class as if the connection were `Direct` on a non-tailnet listener, so a proxy cannot widen the table. A forwarded `Loopback`, `Private` or `UniqueLocal` client keeps ADR 0008 section 8.
**An undeterminable forwarded client gets the same refusal below `full`.** When ADR 0008 section 8 yields `Remote` with no client address for a *header* reason, the client cannot be judged, and an internet client could otherwise send `X-Forwarded-For: x` through a proxy that appends and be admitted in `privacy`. The header reasons are: a **malformed `X-Forwarded-For` entry**, **more entries than `MAX_FORWARDED_ENTRIES`**, a **`Forwarded` header present**, and **`X-Real-IP` without `X-Forwarded-For`**. Each is refused below `full` with the same `403 forwarded_client_refused`; in `full` they are admitted as `Remote`. ADR 0014 carries this row (section 12).
**A connection outlives a request**, so the accept loop also records on each connection from a trusted proxy the worst forwarded-client class it admitted, or `Undeterminable`, and aborts a connection with a recorded value through `ConnectionControl` when the mode is lowered below `full`. ADR 0014 section 3 owns that rule (#358); it is the same abort as for the funnel flag (section 1).

### 4. Peer handling (amends ADR 0008 section 8)

- **A tailnet peer is `Remote`.** Its live transport is the WebSocket (`wss`), never HTTP live. Reasons: the ruling pairs internet clients with fMP4 over wss; a tailnet
  client may be relayed (DERP) over the internet (U24); and whether serve flushes an h2 stream is unmeasured (U4), while `wss` is the transport that must work
  anyway. All tailnet users share the `Remote` pool of ADR 0008 section 7 (`live.remote_streams`, default 8; `remote_streams_per_principal`, default 4).
- **How a tailnet peer is told from an ISP carrier-grade NAT peer.** **Not by address.** 100.64.0.0/10 is shared with ISP subscribers (F6), `whois` is not a
  property of a socket, and `fd7a:115c:a1e0::/48` is not a documented range (U10). A tailnet peer is a connection **accepted on `remote.proxy_listen`**.
  A tailnet peer reaches that listener only through the serve proxy, which `tailscaled` runs: under TUN the kernel does not deliver a packet that arrives on `tailscale0` to a
  loopback destination (Linux, not measured: M15 measures it); under userspace networking the netstack may dial any loopback port (U15), which is why the
  fallback has its own defences below. **A local process can also connect to the proxy listener** (R1, R15). The classifier gains one input, the arrival (`Direct` or
  `TailnetProxy`), set by the accept loop from the listener, never from a header. `TailnetProxy` is `Remote` whatever the peer address and whatever the forwarding
  headers say, and **forwarding headers, `X-Forwarded-For` included, are not read at all on that listener.** A direct source in the Tailscale ranges follows table S of section 3.
- **`fd7a:115c:a1e0::/48` is `TailnetV6`**, a class of its own. It is never classed `Local` by address: a LAN host that claims a source in it gets `Remote`
  and, off a tailnet-bound listener (a wildcard included), is refused below `full`. The ADR 0008 `tailnet_networks` list keeps its role for the live classifier and is checked first. **Config load refuses a `live.tailnet_networks` that does not contain both default prefixes (`100.64.0.0/10` and `fd7a:115c:a1e0::/48`, each covered by an entry; extra entries are allowed): error `TailnetNetworksIncomplete`** (design decision), so an empty or edited list can never leave tailnet IPv6 `Local` through `fc00::/7`.
- **`api.trusted_proxies` and loopback.** With `remote.access = "tailscale"`, **config load refuses a `trusted_proxies` entry that contains a loopback
  address or the proxy listener's address** (typed error `TrustedProxyLoopback` naming the key). Trusting loopback is the #406 hole: whether the header exists is U1. Other
  trusted proxies (a LAN reverse proxy) keep ADR 0008 section 8 for the live class, **and rule F of section 3 applies to the forwarded client address** (a post-header `403 forwarded_client_refused` below `full` for a `Public`, `Cgnat` or `TailnetV6` client, **and for a client that cannot be determined for a header reason: a malformed `X-Forwarded-For` entry, too many entries, `Forwarded` present, `X-Real-IP` alone**).
- **Misdirected serve.** If the owner points serve at the primary listener instead of the proxy listener, a request from a tagged device with no header is
  `Local`. Two defences: (1) a request carrying any `Tailscale-*` header on a non-proxy listener is `Remote` (presence only, never the value, like the
  forwarding headers); (2) #384's static test asserts that the serve target port equals the proxy port. **Residual R2:** a tagged client through a serve
  mapping pointed at the primary listener is not caught. It is the owner's configuration, and `wardenlens doctor` reports it where the LocalAPI allows (U9).
- **Throttle key on the proxy listener (ADR 0009 section 5.3, risks 5 and 9; owner ruling Q2).** **Decided: a connection on the proxy listener has its own peer key, separate from the
  loopback key, and that key is soft, exactly like the loopback key** (not hard): a clean (username, key) pair is always verified, and one login is in flight per key. Reasons: a hard key
  would let one tailnet device, or **one local process connecting to the proxy port**, burn 20 failures and make every tailnet login answer `429` for 15 minutes, which is the
  denial the owner accepted in Q2 turned into a lock-out; brute force stays bounded by the per-pair limit of 5 and the per-username hard ceiling of 100 of ADR 0009, which do not depend on the peer key.
  What remains (R10): within the tailnet all users share the key, so **one slow login holds the single in-flight slot and another tailnet login can answer `503` for a few seconds**; a local
  process on a host install can do the same (R1). The only fix is to trust `X-Forwarded-For`, which a local process can forge and which may not exist (U1); if M1 shows the header is sent and the owner accepts
  that a local process picks its bucket (a risk that exists only on a shared host; in the sidecar the network namespace holds only wardenlens and tailscale), a later amendment may add
  `remote.trust_forwarded_for`. It is not built. **Implementing task: the proxy-listener task (section 14, P1)**, which adds the key kind to the core throttle policy of ADR 0009 section 5.3.
- **The userspace-networking fallback (TUN as the default is the owner's ruling Q6; the defences below are this ADR's own decision, the fix for the round-1 findings S1 and A1).** The default is TUN (decision 7). If tailscaled runs in userspace networking, its netstack may forward
  any inbound tailnet port to `127.0.0.1:<same port>` (U15): a tailnet peer would reach the primary listener from `127.0.0.1`, look local, get plain HTTP, pass ADR 0009's `insecure_transport`
  check (the peer is loopback) and share the loopback throttle key, and could reach the proxy port over plain HTTP without serve's TLS. Defences, in order:
  1. **The 443-only tailnet ACL is mandatory, not a recommendation** (section 9): with it, only port 443 of the node answers a tailnet peer. **It is an acceptance check of #389 in both modes** (M11: a test device cannot connect to any other port of the node, the primary and proxy ports included), and doctor checks it where measurable (U20, the filter read is owned by #380): `remote_acl_not_443_only` (warn) when the node's filter is readable and admits another port, `remote_acl_unverified` (info when tailscaled's TUN is present by point 3, else warn) when it is not readable.
  2. **In the sidecar (L4), a loopback source is not classed `Local` by class.** The rule: a `Loopback` source is `Local` **only because `live.local_networks` lists a loopback range** (ADR 0008 section 8; the default list does), never by its class. The L4 sidecar configuration (written by #384) therefore lists the compose network's private range and **no loopback entry**; #384's static test asserts it. A netstack-originated loopback connection is then `Remote`: wss, no HTTP live. Justification: it needs no detection, no new key, and uses the one mechanism ADR 0008 already has. Rejected: refusing loopback sources on the primary listener in a sidecar, which breaks the container healthcheck (ADR 0014 row E4) and `wardenlens health`. **This defence cannot apply on a host, where loopback must stay `Local`** (point 4).
  3. **Detection, and a severity decided by the hazard (design decisions, rounds 4 and 5; amended by #694).** The interface names are read from `/proc/net/dev` (the text before the colon on each data line; capped at 1 MiB, over the cap is `unknown`; not from `if_inet6` or `fib_trie`, which list addresses, not names, and miss an interface with no IPv6 address). **tailscaled's TUN is recognised by type and by its own address, not by name.** An interface is a TUN device when `/sys/class/net/<name>/tun_flags` exists (so a custom `tailscaled --tun=<name>` is recognised; at most 256 names are examined); if `/sys/class/net` cannot be read the name `tailscale0` is the fallback. The test has three results:
     - **present**: a TUN device exists and the namespace holds one of tailscaled's own `TailscaleIPs`, taken from the status read (section 10, never logged): an IPv6 one on that interface (`if_inet6` carries the name), or an IPv4 one as a `LOCAL` address (`fib_trie` has no interface names);
     - **unknown** (info `remote_userspace_unknown`, never a finding about userspace): the interface names or the address lists cannot be read, or a TUN device exists and the namespace holds an address in the tailnet ranges but the status gave no own address to compare it with;
     - **absent**: every other case. So a TUN device with no tailnet address is absent, and so is one whose tailnet address is not tailscaled's own.

     Reason: every tun or tap device has `tun_flags` (OpenVPN, libvirt, ZeroTier), and NetBird, wireguard-go or a second tailscaled can put a `100.64.0.0/10` address on one, so neither the type nor the range shows that *this* tailscaled is not in userspace. Residual: `unknown` can hide the hazard while the status is unreadable; `remote_down`, `remote_unknown` or `remote_login_required` (warn) is then reported beside it, except when a `Running` status lists no address (M9 checks that it does). The parser has synthetic-file table tests (the #379 row). When `remote.access = "tailscale"` and **the result is absent**, userspace networking is suspected and the severity depends on the hazard, **not on the deployment or on `remote.allow_unprivileged_proxy_port`**:
     - **error, `remote_userspace_hazard` (doctor exit 2) when the effective `live.local_networks` (the default list when the key is unset) covers a loopback address**: a netstack-originated loopback connection is then `Local` (plain HTTP, HTTP live, plaintext login) and every loopback port of the namespace is reachable from the tailnet;
     - **warn, `remote_userspace_netns` otherwise** (the sidecar's default configuration has no loopback entry, so such a connection is `Remote`);
     - **info in both cases only when `BackendState` is exactly `Stopped`** (#694). **A missing socket never lowers, at the default path either**: a non-root userspace tailscaled uses another socket, so the default one is missing while the hazard is live. Nor does a `down` caused by the proxy bind, a refused connection or a timeout, an `unknown` probe, or **`NeedsLogin` and the starting states**: a TUN device that has no address yet looks like userspace beside a foreign one. The cost is an error that may stand until the login is done or while tailscaled is not running at all; it is loud, and it ends with the cause. Doctor and `serve` use the probe's internal outcome (`stopped`, `socket_missing`, `refused`, `timeout`, ...), not the `remote` wire value, which merges them.
     The warn text is fixed and true in each deployment: "tailscaled seems to run in userspace networking: the 443-only tailnet ACL is mandatory (ADR 0015 section 4); on a host install userspace networking is unsupported". The state is **warned**, not degraded: the `remote` wire value is unchanged (health is unauthenticated and gets no sixth value, R8).
  4. **A host install requires TUN; userspace networking on a host is unsupported (design decision), and what enforces it.** On a host loopback must stay `Local` for the owner's own browser, so defence 2 cannot apply there. `serve` logs **one `error` line without a value, from the first probe result on** (not at start, when tailscaled may still be creating its TUN), and one per change, when the hazard of point 3 holds and its lowering rule does not apply; doctor exits 2. **Residual: `serve` does not refuse to run or to admit**, because it cannot tell a netstack-originated loopback peer from the owner's own browser (both are `Loopback` sources); the 443-only ACL (point 1) is the only control, and R13 says so.
  5. **What remains (R13):** a plaintext password login from a netstack-originated loopback peer passes `insecure_transport` (the traffic is encrypted on the wire only if U22 holds, so the secret is not exposed to the LAN, but serve's TLS and the `__Host-` origin are bypassed), and that peer shares the soft loopback throttle key, so a tailnet device can make the owner's own loopback logins answer `503`. When `live.local_networks` covers loopback (the hazard) the peer is also `Local`. Only the ACL (point 1) prevents reaching the port at all.
  6. **The default socket path is one constant owned by core (#727), and it decides no severity (#694).** `wardenlens_core::remote::DEFAULT_TAILSCALED_SOCKET` is `/var/run/tailscale/tailscaled.sock`, the value of the `remote.tailscaled_socket` default of section 6. #720 and #727 let a socket missing at that path lower the hazard; point 3 withdraws that, and with it the comparison of canonical paths. **The code still has the old rule on 2026-12-31**: `lowers_userspace_hazard` in `crates/wardenlens-core/src/remote/mod.rs` is true for `SocketMissingAtDefault`, but no adapter calls it yet. **#380 changes it before it builds the first outcome**: that kind goes, every missing socket is `SocketMissing`, and the expectations that pin the old answer (`src/remote/tests.rs`, `tests/probe_kind_adversary_720.rs` and `tests/probe_kind_adversary_727.rs` of that crate) change with it. **What the compiler enforces:** a `ProbeKind` cannot be constructed outside core. Every variant is `#[non_exhaustive]` and the lowering kind, `Stopped`, is a unit variant with no field to rewrite; `compile_fail` doc-tests pin every variant. **What it does not enforce:** another crate can still *match* a kind with a `{ .. }` pattern, and `ProbeKind::from_backend_state` is public (it returns `Stopped` for the exact text `Stopped`, which is the pass-list, not a forgery). "Severity only through `lowers_userspace_hazard` and `state()`" is therefore a review rule for #379 and #380, not a compiler guarantee.
- **Tailnet address assignment and interface of arrival (ADR 0009 risk 9, U10).** Not verified: the lookup does not document either property. In the
  recommended setup **no tailnet address is trusted**: nothing keys on a tailnet address and nothing classes by one. The full-address key of ADR 0009 section
  5.3 applies only to direct sources in the range on a tailnet-bound listener (Headscale, section 8). That path's residual is R5. **The ADR 0009 section 5.3 change that narrows the full-address key to those sources is owned by P1 (section 14).**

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
| `remote.access` | `"none"` | exact lowercase `"none"` or `"tailscale"`; any other text refused without echoing it; a typed `RemoteAccess` enum. **`"tailscale"` requires an `https://` entry in `api.allowed_origins`** (error `RemoteNeedsHttpsOrigin`, exit 2, decision 1) | `NO_EGRESS_KEYS` (tailscaled's traffic is not Wardenlens's egress, section 12) |
| `remote.proxy_listen` | `127.0.0.1:444` | a socket address of class `Loopback`, port nonzero; **not the same port as any `api.listen` that covers it** (the same address, or a wildcard on that port: error `ProxyListenConflictsApiListen`, exit 2, at config load); **a port at or above the namespace's `ip_unprivileged_port_start` unless `remote.allow_unprivileged_proxy_port = true`** (error `ProxyPortUnprivileged`; **judged at serve start, before the bind, and by `config check`, because it reads the per-namespace sysctl, which config load does not**; an unreadable value counts as 0, fail closed; section 7 H, R-B); **refused when set and `remote.access = "none"`** (no silent ignore) | `NO_EGRESS_KEYS` |
| `remote.allow_unprivileged_proxy_port` (new) | `false` | the owner's statement that nothing else can squat the port (the sidecar's namespace holds only wardenlens and tailscale); `true` with a port below the sysctl value is refused as a stale key (also at serve start; a test row with a lowered sysctl and one with a raised one) | `NO_EGRESS_KEYS` |
| `live.tailnet_networks` (existing, ADR 0008) | both default prefixes | **must contain `100.64.0.0/10` and `fd7a:115c:a1e0::/48`, each covered by an entry** (extra entries allowed); otherwise error `TailnetNetworksIncomplete`, exit 2: an empty or edited list would let tailnet IPv6 be `Local` through `fc00::/7` (section 4) | `NO_EGRESS_KEYS` |
| `remote.tailscaled_socket` | `/var/run/tailscale/tailscaled.sock` (the convention; U9) | absolute, canonical, not inside a recording root, the database directory or the secrets directory (the existing path rules); used only when `remote.access = "tailscale"` | `NO_EGRESS_KEYS` (local IPC) |
| `api.allow_public_bind` (new) | `false` | only meaningful for class `Public` or a wildcard covering one; `true` with a static class that is not `Public` and not a wildcard refused (a stale key is an error) | `MODE_GATED_KEYS`: **`full`** |
| `api.allow_unspecified_bind` (existing) | `false` | as today; the wildcard verdict of section 2 applies at serve start | `NO_EGRESS_KEYS` (a wildcard over private addresses is allowed in every mode; over a public one `api.allow_public_bind` is the gated key) |
| `api.allow_cgnat_bind` (existing) | `false` | as today, plus `TailnetV6` | `NO_EGRESS_KEYS` (basis: section 3, the ruling of 2026-11-29 (3)) |

The default `127.0.0.1:444` is **below the usual unprivileged-port start of 1024 on purpose** (decision 7 H, R-B); port 443 is serve's own on the tailnet address and is not reused. Every new error variant above has its own test (P6), including `TailnetNetworksIncomplete` (empty list, one prefix missing, both present with an extra entry).
Probe interval (15 s), timeout (2 s) and response cap (1 MiB) are constants, not keys (CHG-3). **`remote.access = "tailscale"` makes none of the
bind refusals weaker:** it permits only the proxy listener.

### 7. Deployment

**Both are supported.** Compose is the documented default (S), because ADR 0013 already deploys by compose.

**S, the sidecar.** Constraints, in this order:

1. Serve proxies only to `http://127.0.0.1` (F3), so Wardenlens must share the tailscale container's network namespace: `network_mode: "service:tailscale"`
   on the wardenlens service (Docker's rule that `ports:` is then invalid is the author's knowledge, not run here). The LAN port, if any, is published by
   the **tailscale** service, on a named LAN address, **never `0.0.0.0` and never 443** (#384 mutants flag `0.0.0.0:443:443` and a bare `443:443`).
2. **TUN by default (owner ruling Q6, 2026-12-13).** The tailscale service runs `tailscaled` in TUN mode with `cap_add: [NET_ADMIN]` and `/dev/net/tun`, **on the tailscale service only**
   (never on wardenlens, which keeps `cap_drop: [ALL]`); whether that is the whole set it needs is U21. Reason: under TUN a tailnet peer is expected to reach the node on the interface `tailscale0` with its own tailnet source address, so
   Wardenlens sees a `Cgnat` or `TailnetV6` source, never a loopback one, and table S applies (this expectation is U15, M15, not measured). **Userspace networking (`--tun=userspace-networking`, F8: non-root, ICMP and other non-TCP/UDP traffic not relayed) is only a documented
   fallback** for a Docker host that cannot give `NET_ADMIN`; serve under userspace is U7; **U15** (the netstack may forward any tailnet port to loopback) makes the fallback unsafe unless the defences of section 4 are in place: the mandatory
   443-only ACL, no loopback entry in `live.local_networks` (sidecar), and the doctor and serve warning `remote_userspace_netns`; **on a host install userspace is unsupported** (section 4 points 3 and 4: the hazard decides the severity of doctor's finding). M7 measures serve under both modes.
3. **State volume.** Holds the node key, so it is a secret: its own volume (not the wardenlens state mount), mode `0700`, owned by the container's
   non-root user where the image allows it (U8), **excluded from backups**, never mounted into wardenlens. **The LocalAPI socket directory is a separate volume shared with
   wardenlens, and sharing it is more than reading:** connecting to a unix socket needs write permission on the socket file (Linux), so a process that can connect can send **any**
   request the LocalAPI accepts from that user, not only `GET`; whether a mutation is allowed is U25. A mutation could repoint serve at the primary listener (R2), log the node out or change routes (U25, the author's knowledge).
   The probe in Wardenlens only ever issues `GET` (a code constant, tested by asserting the method of every request), and the tailnet policy has no `funnel` attribute, so a mutation cannot open funnel.
   **Residual R14:** a compromised Wardenlens process with the socket can disturb the node (not the host); it cannot read the node key **only if the volume shared with wardenlens is not the state volume: #384's static test asserts that the two volumes differ (otherwise R6 applies to a compromised Wardenlens)**. **On a host install the guide (#385) says: never make the wardenlens user `tailscaled`'s `--operator`** (the flag exists in the CLI as the author knows it, U25), because that grants the same mutations.
4. **Image pinned by digest**: `image: <name>@sha256:<64 hex>`; the digest is the owner's choice at deployment time (not chosen here, not measured).
5. **Auth key.** One-off, **tagged** (`tag:nvr`), pre-approved, **non-ephemeral**, expiry as short as is practical (1 to 90 days, F9; the key is used once
   and then deleted), delivered as a **Docker secret file**, never in config, `environment:` (`docker inspect` shows it), `.env` or logs. A tagged node has
   key expiry disabled by default (F9), so the NVR does not drop off the tailnet after 180 days; the residual is that stolen state is permanent access until
   the owner removes the node (R6). Reusable keys are not used (a stolen reusable key mints nodes). How the image reads a key from a file is U8: if it
   cannot, the fallback is an interactive `tailscale up` login whose URL is read from the container (U23), no key ever created (it expires in 180 days unless
   tagged; the guide says so).
6. The serve configuration is a file in the sidecar's mount (U8), written by #384: one HTTPS handler on 443 to `http://127.0.0.1:Q`, **no funnel entry**.
7. **No squatting in the sidecar (R-B).** The shared network namespace holds only the wardenlens and tailscale containers, so no unprivileged local user of the host can bind `127.0.0.1:Q` there; the proxy
   port may be unprivileged (`remote.allow_unprivileged_proxy_port = true` in the sidecar's config, which `docs/config.docker.toml`'s sidecar variant sets).

**H, the host package.** `tailscaled` as an operating-system package (nothing is shipped, out of scope); Wardenlens runs as a host service or in
`network_mode: host` with a specific LAN address (ADR 0009 section 8.8 option b, discovery works); serve targets the proxy port; the LocalAPI socket is the package's. **A host install requires TUN: userspace networking on a host is unsupported** (section 4 points 3 and 4: doctor reports the hazard at error level and `serve` logs it; on a host with loopback in `live.local_networks` the 443-only ACL is the only control and the peer would be `Local`).
**The proxy listener defaults to a privileged port (owner ruling Q7, 2026-12-13).** On a host, tailscaled's serve connects to `127.0.0.1:Q`, but an unprivileged local user can bind that
port first while Wardenlens is down (or before it starts): serve would then deliver tailnet users, under a valid `*.ts.net` certificate, to that process, which can phish passwords and session cookies (the first draft's "a local process gains nothing" was wrong, R15).
Defence: **`remote.proxy_listen` defaults to `127.0.0.1:444`. At serve start, before the bind, Wardenlens reads the unprivileged-port start of its own network namespace (`/proc/sys/net/ipv4/ip_unprivileged_port_start`; per namespace on Linux, not measured here) and a port at or above it is refused with `ProxyPortUnprivileged` (exit 2, the port stays free) unless `remote.allow_unprivileged_proxy_port = true`; an unreadable or unparseable value counts as 0** (fail closed: every port is then unprivileged; a hardened unit with `ProcSubset=pid` makes the file unreadable and would force the key, so the guide's unit snippet must not set it, #385) (section 6; design decision: the first round used the constant 1024). Binding below that value needs `CAP_NET_BIND_SERVICE` (Linux).
Two ways to let the unprivileged service bind it: (a) **chosen: a granted capability**: the systemd unit sets `AmbientCapabilities=CAP_NET_BIND_SERVICE` and `CapabilityBoundingSet=CAP_NET_BIND_SERVICE` (the unit snippet is in the guide, #385; no unit is shipped here), **and in `network_mode: host` under compose with `cap_drop: [ALL]` the wardenlens service needs `cap_add: [NET_BIND_SERVICE]`** (Docker, not run here); (b) systemd socket activation: **not chosen for v1**, it needs
inherited-descriptor support (`LISTEN_FDS`) and an ownership check in the accept loop; it is the alternative if the capability is unwanted.
**A failed proxy-listener bind is not a config error (design decision, round 3).** If the bind fails at runtime (the port is taken, or the capability is missing), `serve` logs one `error` line that names the cause and the remedies (ERR-6), does **not** start the proxy listener, **keeps running** (every other listener and the LAN are unaffected: LAN access never depends on tailscale), reports `remote` = `down`, and retries on the 15 s probe tick, **re-reading the sysctl and re-applying `ProxyPortUnprivileged` on every retry** (a sysctl lowered since the start refuses the bind unless the key is set, and logs it). P1's test: occupy the port, start `serve`, assert the primary listener answers and health says `remote: down`, free the port, assert the next retry binds.
**Residual R15 (squatting), narrowed:** the sysctl is read, so a lowered value refuses the default unless acknowledged; what remains is the acknowledgement key (the owner's statement that nothing can squat), root, and any process that holds the capability. Doctor reads the same sysctl and reports `proxy_port_unprivileged`, section 11. **The long-term fix is a unix-socket proxy target with a peer-credential check (U6, M6)**, which would let Wardenlens prove the connection comes from tailscaled; it is not available today. The sidecar does not have the problem (point 7).

### 8. Coordination server: Headscale

Headscale removes the dependency on Tailscale Inc's coordination service (and DERP, if the owner configures its own relay map: how the default map behaves is
unmeasured, so privacy-minded owners must check). Documented (F10): MagicDNS, tags, node attributes, OIDC. **Serve and Funnel are linked to open issues,
and `tailscale cert` is not listed, so the recommended path is unmeasured on Headscale (M14).** What changes for a Headscale owner:

1. Try the same serve setup; the doctor and #389's checks (the same list) tell the owner if it works.
2. If not: **L5**. Wardenlens's own TLS listener (ADR 0009 section 8) binds the node's tailnet address (`api.allow_cgnat_bind = true`, class `Cgnat` or
   `TailnetV6`), with a certificate from the owner's own CA (ADR 0009 section 8.4 recipe) or ACME, and `allowed_origins` of that name. Clients are `Remote`.
   Peers arriving on that listener are admitted in every mode (table S, listener class `Cgnat` or `TailnetV6`). The Tailscale-specific code (probe, funnel) is off; `remote.access = "none"`.
3. Residuals: R5 (the weak host model, U10, on which L5 depends): a host firewall rule dropping the tailnet address on any interface but the tailnet's is recommended in the
   guide; Headscale's policy syntax is U11.

### 9. Tailnet ACLs

Rules: only the owner's devices reach the NVR (by group or tag); **only port 443, which is mandatory and an acceptance check (this ADR's decision, section 4 and M11; the owner's ruling Q6 covers only TUN as the default), not a recommendation**; the NVR initiates nothing (no rule with `src: tag:nvr`; tailnet policy is
default deny, U11); no `nodeAttrs` entry grants `funnel`. The NVR's own control-plane and relay connections are tailscaled's egress by the owner's ruling of 2026-11-29 (3), not tailnet traffic.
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
  with a 2 s timeout every 15 s, a 1 MiB response cap, and only two fields read (`BackendState`, and `TailscaleIPs` for the TUN test of section 4 point 3). The path, request shape and values are U9 and the CLI marks
  `status --json` as unstable (F7), so the mapping is a pass-list. **Over the cap:** the body is **not parsed at all** (a truncated JSON document is never read), the state is `unknown`, one `warn` line
  `remote_status_oversize` is logged per change, and doctor reports `remote_unknown`; a large tailnet may therefore stay `unknown` (U18). A narrower endpoint is not assumed: M18 looks for one, and #380 uses it only if the owner records it.
- **The funnel-state read (U9).** A second `GET` of the serve configuration (the endpoint and shape are U9; the same method, 2 s timeout and 1 MiB cap), made on the same 15 s tick, giving **independent outputs** (design decision, round 5): (1) the **flag** (`true`, `false`, `unknown`): `true` when any funnel-enabled handler, **at any path**, targets the `remote.proxy_listen` port on a loopback host; (2) **aims at another Wardenlens port** (`yes`, `no`, `unknown`): `yes` when any funnel-enabled handler targets a Wardenlens listener port on this node and does not set the flag (finding `funnel_target_not_proxy`); (3) **funnel on a non-Wardenlens port of this node** (`yes`, `no`, `unknown`; finding `funnel_other_port`). A config can hold all three at once (for example `/` to the proxy port and `/raw` to `api.listen`), and none hides another. **Target normalisation (amended by #694):** a recognised form is `[<scheme>://]<host>:<port>[/<path>]` or a bare `<port>`, where the scheme is absent or one of `http`, `https`, `https+insecure`, `tcp`, `tls-terminated-tcp` (the TCP-forward forms are unmeasured, U9) and `<host>` is a name or an IP literal (a bare port means loopback). **A host is on this node when it is `localhost`, any loopback address (`127.0.0.0/8`, `::1`) or any address of the section 11 interface list; only then is the port compared, by number.** So funnel to the node's own LAN or bridge address with a Wardenlens port, the proxy's number included, gives output 2 `yes`: the proxy listens on loopback only. **Any other host (or any address that is not loopback while the interface list is unreadable), and any unrecognised form (a unix-socket path, a file or text handler, an unknown scheme, an unparsable port), makes each output `unknown` unless it is already `true` or `yes`, never `false` or `no`**: a name or a Docker host's address may still lead back here. **A serve configuration with a field the type does not know is an unreadable shape** (`deny_unknown_fields` at every level, no default that hides it), because the new field may be another way to publish a port. A failed read or an unreadable shape gives `unknown` for all three. **Reported:** one `warn` log line per change (`remote_funnel on` or `off`, values only, no address or name) and the doctor findings of section 11; **not in health** (unauthenticated, R8).
  **Enforced: below `full`, while the flag is `true`, new connections are refused, every request on an open proxy connection gets `403 funnel_refused`, and open proxy connections are aborted when the flag flips** (section 1, table A); `unknown` and `false` admit.
- **Status-body handling.** The response body is read into a bounded buffer and deserialised into a type that **has only the fields used**: for the status `BackendState` and `TailscaleIPs` (at most 8 IP literals, else none; no `Debug` or log shows them; other status fields are skipped), for the funnel read each handler's funnel bit and its target; **the body is never logged, echoed, put in an error or kept after the parse**, and a parse error carries a fixed variant, never the serde text (which can quote the input; SEC-6, ERR-5).
- **State (`RemoteState`, wire names fixed):**

| wire value | when |
|---|---|
| `not_configured` | `remote.access = "none"`; the socket is never opened |
| `up` | the socket answered and `BackendState` is exactly `Running` |
| `login_required` | exactly `NeedsLogin` or `NeedsMachineAuth` |
| `down` | the socket is missing, refused, or timed out, or exactly `Stopped` |
| `unknown` | anything else: another string, an over-long (over the cap) or malformed body, an empty string |

  The strings are the author's knowledge (U9), **not in the lookup**; a wrong string yields `unknown`, never a false `up`. `up` means "tailscaled is running",
  **not** "the serve mapping to the proxy port exists", which is not checked in v1 (R7; the manual check is in #389).
- **Health body (amends ADR 0004 section 9).** `GET /api/v1/health` gains `"remote":"<wire value>"`, **unauthenticated** like `mode` (epic #343 ruling 5) and
  `ui`. Values only: no address, name or key. Residual R8: a LAN peer learns that remote access is configured, and when it is down. The container
  healthcheck still keys on `status` only: **tailscale down never makes the container unhealthy.**
- **Tailscale down, or tailscaled absent at start:** `serve` starts, the LAN listener is unaffected, health says `down` (or `unknown`), the probe retries
  forever, one log line per state change (the value only). **LAN access never depends on tailscale.**

### 11. Exposure detection: `wardenlens doctor`

**Where doctor runs (design decisions, rounds 4 and 5).** The namespace-bound checks (every `remote_*`, `funnel_*` and `proxy_port_unprivileged` finding, the interface list and the TUN test) judge the network namespace **doctor itself runs in**, so doctor must be run where `serve` runs: for the sidecar, `docker compose exec <wardenlens service> wardenlens doctor`. Doctor learns whether it is in that namespace by **one test, with `remote.access = "tailscale"`: is the exact `remote.proxy_listen` address and port, or the exact `api.listen` address and port, in state LISTEN in its own `/proc/net/tcp` or `/proc/net/tcp6`** (state `0A`; the address is matched, not only the port, so an unrelated host process on the same port number does not make a host doctor believe it is in the sidecar; both files were read for column count only, 17; the hex address layout is Linux, not measured). **Neither listens:** each namespace-bound check is reported as **`remote_not_applicable`** (info, fixed reason `serve_not_listening_here`), never as a finding that would be false (a host doctor cannot see the sidecar's TUN interface). **`api.listen` listens but the proxy address does not:** **`remote_proxy_bind_failed`** (error, exit 2: `serve` runs here but its proxy listener is not bound, a failed bind (section 7 H) or not yet bound), and the other namespace-bound checks still apply, so a failed bind cannot hide the userspace hazard. Justification: the listeners are the sockets that exist only where `serve` runs; rejected: a `/.dockerenv` or cgroup test (unmeasured, deployment-specific) and the LocalAPI socket (a shared volume makes it visible from the host). Residual: before `serve` starts, or while it is stopped, the remote checks say not-applicable; a host process on exactly the same address and port as the sidecar's listener would still make a host doctor believe it is in the sidecar (run doctor in the container). The config-only checks (`public_bind`, `cgnat_bind`, `mode_full_exposure`) always apply. **The UPnP check runs where the LAN is reachable by multicast.** On a host with a host binary, `wardenlens doctor`. **For the default sidecar deployment, which has no host binary, the owner runs `docker compose run --rm wardenlens-doctor-upnp`** (Docker, not run here: U26, M26; amended by #694, because `docker compose run` has no `--network` option and the wardenlens service's own `network_mode: "service:tailscale"` applies to `run` too). It is a service of the sidecar's compose file (#384) with a profile, so `up` does not start it: the same `image:` reference as the wardenlens service (no version drift), the configuration file mounted read-only, `network_mode: host` (the multicast path), `cap_drop: [ALL]`, no `ports:`, no secret, and `entrypoint: ["/usr/local/bin/wardenlens"]` with `command: ["doctor", "--only-upnp"]`, because the image's own entrypoint (`docker/entrypoint.sh`) refuses to start without the vault key and the check needs none. `--only-upnp` skips every namespace-bound check, so there is no `remote_not_applicable` noise and no false hazard. **It reports every enabled TCP mapping to one of this host's addresses at warn**, on whatever port: the published host port is in the compose file, not in the configuration, so doctor cannot tell it from a foreign one. Rejected: requiring a host-installed binary, which the sidecar deployment does not ship; an option that names the published ports, which is wrong as soon as the compose file changes. In a bridge namespace the check cannot be answered and reports `upnp_unknown` with a fixed reason (R12).

Doctor runs only when the owner runs it. Apart from the UPnP check below, which sends SSDP multicast `M-SEARCH` datagrams and then **unicast** HTTP to the default gateway(s) only, it makes no network connection: no what-is-my-IP and no STUN. **The dial counter of #379 counts unicast connects only**: it asserts 0 to any address that is not a gateway of the fake route table; the multicast datagrams (group `239.255.255.250:1900` or `[ff02::c]:1900`, TTL or hop limit 1) are exempt from the counter and asserted separately (exactly one datagram **per search target (two: `InternetGatewayDevice:1` and `:2`) per family per default-route interface**, to the group, out of that interface). Finding ids are fixed (the JSON output uses
them):

| id | severity | what | how |
|---|---|---|---|
| `public_bind` | warn | a listener of class `Public` (only reachable in `full`) | config |
| `wildcard_global_interface` | warn | a wildcard listener while a local interface has an address outside the pass set of section 2 (`Public` or `Refused`) | config plus interface list |
| `cgnat_bind` | warn | a listener of class `Cgnat` or `TailnetV6` | config |
| `funnel_enabled` | warn | funnel is on for this node and targets the proxy listener; **below `full` the proxy listener refuses connections while it is on** (section 1) | LocalAPI if it answers (U9), else `funnel_unknown` |
| `funnel_target_not_proxy` | **error** below `full` (exit 2), info in `full` | **any** funnel-enabled handler targets a Wardenlens listener port on this node, by a loopback or an own LAN or bridge address, other than the proxy listener (sections 1 and 10); raised even when the flag is also `true`; not blocked, only detected; the residual when the serve configuration is unreadable is `funnel_unknown` | LocalAPI (U9) |
| `funnel_other_port` | warn | a funnel-enabled handler targets a port of this node that is not a Wardenlens listener's (for example staging, ADR 0013): reachable from the internet through the relays; admission is unchanged | LocalAPI (U9) |
| `funnel_unknown` | info | the funnel state could not be read, or a target is on another host or of an unrecognised form (section 10); the policy is the control | n/a |
| `remote_down`, `remote_login_required`, `remote_unknown` | warn | the state of section 10 | probe |
| `remote_userspace_hazard` | **error** (exit 2); info only when `BackendState` is exactly `Stopped` | `remote.access = "tailscale"`, **tailscaled's TUN is absent** (type plus one of its own addresses, section 4 point 3, U16) and the effective `live.local_networks` (the default list when unset) covers a loopback address, **whatever the deployment**, and a foreign tun or tap device does not hide it (section 4, point 3) | interface names from `/proc/net/dev`, `/sys/class/net/<if>/tun_flags`, the address lists, `TailscaleIPs` of the status, config |
| `remote_userspace_netns` | warn; info only when `BackendState` is exactly `Stopped` | the same without loopback in the effective `live.local_networks`: userspace networking suspected, fixed text "the 443-only tailnet ACL is mandatory; on a host install userspace networking is unsupported" | the same |
| `remote_userspace_unknown` | info | the TUN test of section 4 point 3 is `unknown`: names or address lists unreadable, or a tailnet-range address beside a TUN device and no own address in the status to compare | the same |
| `remote_not_applicable` | info | neither the exact proxy address nor the exact `api.listen` address listens in doctor's namespace (reason `serve_not_listening_here`, above) | `/proc/net/tcp`, `/proc/net/tcp6` |
| `remote_proxy_bind_failed` | **error** (exit 2) | `api.listen` listens in doctor's namespace and the proxy address does not (above) | `/proc/net/tcp`, `/proc/net/tcp6` |
| `remote_acl_not_443_only` | warn | the node's packet filter is readable (U20) and admits a port other than 443 | LocalAPI |
| `remote_acl_unverified` | info when tailscaled's TUN is present (section 4 point 3), else warn | the filter could not be read: the owner's M11 check is the control | LocalAPI |
| `proxy_port_unprivileged` | warn (info when `remote.allow_unprivileged_proxy_port` is true) | `remote.proxy_listen`'s port is at or above the namespace's `ip_unprivileged_port_start` (read as at serve start; unreadable counts as 0), so a local user could squat it (R15) | config plus one `/proc` read |
| `mode_full_exposure` | info | the mode is `full`, so internet exposure is permitted | config |
| `upnp_mapping_to_wardenlens` | warn | an enabled TCP port mapping on the router points at one of this host's addresses and one of our listener ports | UPnP, below |
| `upnp_mapping_to_host` | info; **warn for a TCP mapping under `--only-upnp`** (#694) | an enabled mapping points at this host on another port (for example tailscaled's UDP port, U13) | UPnP |
| `upnp_table_read` | info | the gateway's table was read to its end (fault 713) and no mapping points at Wardenlens (under `--only-upnp`: no TCP mapping points at this host) | UPnP |
| `upnp_unknown` | info | no gateway answered, or its answer was refused, hostile or over a bound, or the table ended by anything other than fault 713: never reported as clean. It carries one fixed `reason`: `no_default_route`, `gateway_not_lan` (a metadata address included), `no_answer` (also what a bridge namespace gets), `answer_refused`, `bound_exceeded`, `truncated` or `fault` | UPnP |

Warnings give exit 1; info never changes the exit; an `error` finding and a config error are exit 2 (#379). **Interface enumeration needs no crate:** read
`/proc/net/if_inet6` (one line per address: 32 hex digits, index, prefix length, scope, flags, name) and the `Local:` table of `/proc/net/fib_trie`
(a leaf line `|-- <address>` and its suffix lines, each judged on its own, for example `/32 host LOCAL` or `/8 host LOCAL`; section 2), both observed on 2026-12-12 and 2026-12-13, each capped at 4 MiB (over the cap: the check is `unknown`, reported as
info, never as clean), Linux only. **The interface *names* come from `/proc/net/dev` only** (the text before the colon on each data line, capped at 1 MiB), and **whether a name is a TUN interface comes from `/sys/class/net/<name>/tun_flags`** (section 4, point 3), because the address files list addresses, not interfaces: an interface with no IPv6 address is absent from `if_inet6`, and `fib_trie` has no names. **A prefix local route counts as its class when the whole prefix lies in one class; only a prefix that spans classes makes the list unjudgeable** (section 2): the wildcard verdict is then `WildcardUnjudged` and doctor reports `unknown`, never clean. A port in core (`InterfaceAddrs`, `InterfaceNames`) lets the tests use a fake; the adapters are cli code with table tests over synthetic
files (an IPv4-only TUN interface, an IPv6-disabled namespace, a custom TUN name, no TUN interface, an over-cap file, a real-shaped `Local:` table with `127.0.0.0/8`). **Docker blind spot (R9):** inside a container the list shows container interfaces, never the host's public address, so `wildcard_global_interface` is
silent there; the container's published address is checked statically (#384) and by the manual scan.

**UPnP/IGD detection (#386): implemented, in every mode (owner ruling Q4, 2026-12-12, which reverses this ADR's first draft).** It is LAN only and never
touches the internet; it runs only inside `wardenlens doctor` (`--no-upnp` skips it); `serve` never runs it. **All of its traffic goes through the `Connector`** (ADR 0014 row E16, purpose `doctor_upnp`: `datagram` for SSDP, `connect` for HTTP, vetted IP literals, no DNS). Specification, all bounds constants:

- **"The gateway" is the next hop of the default route**, read from `/proc/net/route` (rows with destination `00000000`, mask `00000000`, flags with `RTF_UP` and `RTF_GATEWAY`, **every row tied for the lowest metric is a gateway** (ECMP), at most 4; **the gateway column holds the address octets in network order printed as a native-endian hex integer** (Linux; the format is the author's knowledge, only the column count was read): the parser reads the hex as a `u32` and takes its native-endian bytes, so on a little-endian host `010200C0` is `192.0.2.1` (synthetic; tests have a little-endian row and a big-endian row)) and
  `/proc/net/ipv6_route` (rows with destination of 32 zero digits and prefix length `00`, flags with `RTF_UP` and `RTF_GATEWAY`, a non-zero next hop, tied for the lowest metric, the same cap; the last column is the interface name). Both were read for column counts only (11 and 10). A
  host with no default route, or a gateway whose class is not `Private`, `UniqueLocal` or `LinkLocal` (ADR 0014 E16: the router must be LAN or link-local), has no gateway: the answer is `upnp_unknown` for it. **A next hop that is a cloud metadata address (`169.254.169.254`, `fd00:ec2::254`, `fd20:ce::254`, `100.100.100.200`, compared in canonical form: ADR 0014 section 4.2 step 2a) is refused as `gateway_not_lan`, whatever its class** (#694). **The next-hop set that `wardenlens-egress` reads itself is authoritative**; doctor's own read of the route table only drives the iteration and the reason text. The files are capped at 1 MiB each and parsed from synthetic text in tests (a port `RouteTable` in core, a `/proc` adapter in cli).
  **Every gateway is queried and the worst result wins** (also across IPv4 and IPv6): `upnp_mapping_to_wardenlens` beats `upnp_unknown` beats `upnp_table_read`, and a gateway that does not answer counts as `upnp_unknown`; `upnp_table_read` is reported only if every gateway and service ended in fault 713 and no mapping points at Wardenlens.
  Only routers that are default gateways are queried: a second router behind one (double NAT) is not seen (R12).
- **Discovery.** **One UDP `M-SEARCH` datagram per search target, per family and per default-route interface** (gateways tied on metric can sit on different interfaces, section 11 gateway rule; two search targets, `urn:schemas-upnp-org:device:InternetGatewayDevice:1` and `:2`, so two datagrams per family per interface, each with its own `ST`), each out of its own interface only: to `239.255.255.250:1900` for an IPv4 gateway and to `[ff02::c]:1900` for an IPv6 one, multicast TTL or hop limit 1,
  `MX: 2`, from an ephemeral port. Listen **3 s** per datagram sent and accept at most **8** datagrams of at most **2 KiB** in all per interface; anything else is dropped.
  **A response counts only if its source address is a gateway** (the same 128 or 32 bits and, for IPv6 link-local, the same zone: below). A response from any other LAN host is dropped. **This is not proof**: a host that spoofs the gateway's address (ARP or neighbour-discovery spoofing) can still answer and show a clean table (R12); the manual external port scan is the proof.
- **Connector requirements (ADR 0014 section 4.6, #349).** All SSDP traffic goes through `Connector::datagram`. Its pass list needs a **`doctor_upnp` arm** that allows `send_to` **only** to `239.255.255.250:1900` and `[ff02::c]:1900` (beside the WS-Discovery group `239.255.255.250:3702`) and accepts `recv_from` **only** from a gateway of class `Private`, `UniqueLocal` or `LinkLocal`, for this arm only, never a metadata address; and the call takes the **outgoing interface** (`IP_MULTICAST_IF` for IPv4, `IPV6_MULTICAST_IF` for IPv6), which the per-interface `M-SEARCH` needs. Row in section 12.
- **IPv6 link-local zone comparison.** An address in `fe80::/10` has no meaning without its zone (interface index). Two link-local addresses are equal only if the 128 bits are equal **and the zones are equal**. The datagram source's zone is the `scope_id` the socket reports; the gateway's zone is the index of the interface in the default-route row,
  looked up by name in the `/proc/net/if_inet6` list (no resolver); a `LOCATION` literal carries its zone as `%25<name or index>` (RFC 6874) and resolves the same way. A link-local literal with no zone, with an unknown zone, or with a zone different from the gateway's is refused. A non-link-local address ignores the zone.
- **`LOCATION`.** It must be `http://<IPv4 or IPv6 literal>:<port>/<path>`, at most 256 bytes, **no DNS, no redirect, no `https`**, and **the literal must equal the
  datagram's source address** (zone rule above; a LAN device cannot point doctor at a third host: no SSRF). It is fetched with the hyper client already in the cli **over a stream from the `Connector`** (never `HttpConnector`, which ADR 0014 section 4.7 bans), timeout 2 s,
  body cap **64 KiB**.
- **Parsing hostile router XML (the device description and every SOAP answer use the same scanner).** A hand-written bounded scanner in core (pure, takes bytes), a tokenizer with these rules, each a hostile-corpus case:
  - input must be valid UTF-8 (an invalid sequence, a NUL byte: error); a single leading UTF-8 byte-order mark is accepted;
  - **the XML declaration `<?xml ... ?>` is accepted only at offset 0** (after the optional BOM), at most 256 bytes, with `encoding` absent or `UTF-8` (any case); a declaration anywhere else, or with another encoding, is an error; **every other processing instruction `<?target ...?>` is an error**;
  - **comments `<!-- ... -->` are skipped, never interpreted**, at most 1 KiB each, counted as one node each; a `--` inside a comment, or an unterminated comment, is an error;
  - **CDATA `<![CDATA[ ... ]]>` is accepted as element text only**, never outside an element; its bytes count toward the 256-byte text bound; an unterminated section is an error; there is no entity processing in it;
  - **any `<!DOCTYPE`, `<!ENTITY` or other `<!` token that is not a comment or CDATA start is an error, and the byte sequences `<!DOCTYPE` and `<!ENTITY` are refused anywhere in the input, comments and CDATA included** (a deliberate over-refusal: no entity expansion can be reached by any tokenizer difference);
  - only the five predefined entities are read, any other `&` is plain text and numeric character references are not decoded;
  - nesting depth at most **16**, at most **2000** nodes (elements, comments and CDATA sections together), element text at most **256** bytes, a start tag (attributes included) at most 1 KiB, attributes otherwise ignored **but quote-aware: an attribute value must be quoted (single or double), a `>` inside a quoted value does not end the tag, a `<` inside a quoted value is an error, and an unterminated quote is an error at the 1 KiB bound**, element and attribute names at most 64 bytes, namespace prefixes ignored (local names compared); a `<` inside a tag is an error;
  - exactly one root element; after it only whitespace and comments;
  - any violation is a typed error and the answer `upnp_unknown`. It extracts the `controlURL` of **every** service whose type is `urn:schemas-upnp-org:service:WANIPConnection:1`, `:2` or `WANPPPConnection:1` (at most 4 services; more is `upnp_unknown`), each of which must be a path of at most 256 bytes on the same host and port, **made only of RFC 3986 path characters (unreserved, sub-delims, `:`, `@`, `/` and `%` followed by two hex digits), starting with `/`, with no query, fragment, space, CR, LF or other control byte** (corpus rows for each).
- **The one action.** `GetGenericPortMappingEntry` (read only), by SOAP `POST` to each service's path with `SOAPAction` for the service type found, `NewPortMappingIndex` from
  **0 up to at most 127** (128 entries), per service. **The end of a table is the SOAP fault `713` (`SpecifiedArrayIndexInvalid`, IGD; UNMEASURED, U19, M19).** A fault arrives as an **HTTP 500** answer (IGD and SOAP over HTTP, the author's knowledge, not measured) whose body is read by the same scanner: **a `UPnPError` with `errorCode` 713 ends that service's table normally (complete); any other fault, any other non-200 status, and a 500 with a body the scanner refuses, ends that service's loop at once as incomplete (`upnp_unknown`)**, with the mappings already read still reported (including a 714 at index 0, which a rogue or odd responder can answer to look empty). **A table with entries at all of 0..127 and no 713 is reported as `upnp_unknown` (truncated)**; a table of exactly 127 entries ends at index 127 with a 713 and is complete. **2 s per request, 15 s
  per service, 60 s for the whole check, 16 KiB per response** (what is not finished counts as unknown), each response read by the scanner above. No other action is ever sent: **`AddPortMapping`, `DeletePortMapping` and `GetExternalIPAddress` are never built** (a test
  asserts the action name of every request; the last would put the public address into the process). Fields read: `NewInternalClient` (an IP literal, else the
  entry is skipped),
- **Points at Wardenlens.** The entry is enabled, the protocol is `TCP`, **`NewInternalClient` equals one of this host's interface addresses (the section 11
  list) and `NewInternalPort` equals the port of `api.listen` or of `remote.proxy_listen`** (a wildcard listener matches any host address). Then
  `upnp_mapping_to_wardenlens` (warn). An enabled mapping to a host address on any other port is `upnp_mapping_to_host` (info; warn for TCP under `--only-upnp`). **Limits (R12):** from inside a
  Docker bridge container multicast does not reach the LAN and the published host port differs from the container port, so doctor reports `upnp_unknown`: run it
  on the host (or as the service `wardenlens-doctor-upnp` above) for this check. A UDP mapping, a static forward, an IPv6 pinhole and a router behind the gateway are not seen.
- **Output.** Fixed finding ids and fixed text: no address, port, router name or mapping description (SEC-6).
- **Crates (SEC-8).** None: the `Connector` (ADR 0014, `wardenlens-egress`) owns the sockets (`datagram` with multicast TTL, `connect`), the `hyper` client runs over its stream, and the scanner is hand-written. **Nothing in doctor calls `tokio::net::UdpSocket` or `HttpConnector` directly** (ADR 0014 section 4.7 lint). #386 therefore depends on the connector tasks (the datagram path of #349 and the TCP `connect`).
  A crate for XML or SSDP is not allowed without its own SEC-8 review. Tests: a fake gateway on loopback behind a fake `Connector` and a fake route table (SSDP answer and SOAP), a rogue responder at another address (dropped; the unicast dial counter stays 0 to it), the hostile corpora above, each with a hang guard.
- **ADR 0014 row:** section 12.

**Manual external port scan (documented in #385, run by the owner).** From a network outside the LAN (for example a phone hotspot), scan every global
address of the host (`<public-ipv4>` and each global IPv6 address): all TCP ports (`nmap -Pn -p 1-65535 <address>`) and the common UDP ports. Pass: **no
Wardenlens port** (the primary port, the proxy port, 443, 8080, 8443) is open or filtered-open. A tailscaled UDP port may appear (U13, R3); it is not
Wardenlens's and is reported to the owner as such. Also read `tailscale serve status` and `tailscale funnel status` (U23): only the one mapping, no funnel.

### 12. Rows for ADR 0014 (#345, merged as `613c2c0`: it carries these)

| purpose | minimum mode | peer classes | owner | enforcement |
|---|---|---|---|---|
| Tailscale coordination and DERP (tailscaled's own egress, **not through Wardenlens's choke point**) | `privacy`: the one named external dependency | n/a (not our connection) | the owner installs tailscaled | allowed by the owner ruling; `remote.*` keys are `NO_EGRESS_KEYS` |
| tailscaled LocalAPI status and serve-configuration read over a unix socket | `privacy` (local IPC) | none | cli `wiring/remote.rs` (#380) | not egress; fixed constants; `GET` only |
| inbound with arrival `TailnetProxy`: admitted from a `Loopback` source in every mode; **refused from any other source class in every mode; refused below `full` while the funnel flag is `true`** (the flag is `true` only when a funnel-enabled handler targets the proxy-listener port): **checked at accept and on every request (`403 funnel_refused`), and open `TailnetProxy` connections, WebSockets included, are aborted through `ConnectionControl` when the flag flips to `true`** | `privacy` (admit); `full` (funnel on) | `TailnetProxy` | cli accept loop (P1, #358) | table A of section 3 |
| inbound, `Direct`, source `Cgnat` or `TailnetV6` on a listener whose own class is `Cgnat` or `TailnetV6` | `privacy` | as above | #358 | table S |
| inbound, `Direct`, source `Cgnat` or `TailnetV6` on any other listener (a wildcard, class `Unspecified`, included), and `Public` sources | `full` | | #358 | table S |
| inbound whose local address is `Public` | `full`, **and only with `api.allow_public_bind`** | | #358 | table L |
| inbound from a `LinkLocal`, `Unspecified` or `Refused` source, or to a `Refused` or `Unspecified` local address | **refused in every mode** | | #358 | tables S and L (ADR 0014 section 2.1 for `LinkLocal`) |
| `tailscale funnel`, a port forward, a public reverse proxy, a `Public` or wildcard-over-public listener | `full` | | owner | **`api.allow_public_bind` governs a public *listener* and a public local address (a `MODE_GATED_KEYS` row at `full`; a wildcard over private addresses is allowed in every mode); a `Public` *source* on a private bind needs `full` only, not the key (table S, design decision)**; funnel is detected and, below `full`, refused at the proxy listener while the probe reads it on (section 1) |
| `wardenlens doctor` interface list and route table reads | `privacy` | none (a local read) | cli | none |
| UPnP/IGD mapping query by `wardenlens doctor` (purpose `doctor_upnp`: SSDP multicast to `239.255.255.250:1900` TTL 1, and `[ff02::c]:1900` hop limit 1 when the default route is IPv6, plus HTTP/SOAP to the gateway) | **every mode** (`privacy` and up): LAN only | the **default route's next hop** only, of class `Private`, `UniqueLocal` or `LinkLocal` (the one `LinkLocal` exception of ADR 0014 section 2.1), **never one of the four metadata addresses** (section 11); the reply source and the `LOCATION` literal equal it, zone included; no DNS | cli doctor (#386) | through the `Connector` (`datagram`, `connect`) with a vetted IP literal; opt-out `--no-upnp`; never run by `serve` |
| a request from a trusted LAN proxy (`api.trusted_proxies`) whose **forwarded client address** classes as `Public`, `Cgnat` or `TailnetV6`, **or whose forwarded client cannot be determined for a header reason** (a malformed `X-Forwarded-For` entry, more entries than `MAX_FORWARDED_ENTRIES`, a `Forwarded` header present, `X-Real-IP` without `X-Forwarded-For`) | refused below `full` with a post-header `403 {"error":"forwarded_client_refused"}`; admitted in `full` (as `Remote`); a forwarded `LinkLocal`, `Unspecified` or `Refused` client is refused in every mode | | cli accept path and classifier (#382) | rule F of section 3: table S applied to the forwarded class as if `Direct` on a non-tailnet listener, plus the undeterminable case (ADR 0014 section 3 carries the undeterminable row, and the abort of such a connection on a lowering) |
| the connector's datagram pass list, arm `doctor_upnp` (`Connector::datagram`) | `privacy` (every mode) | `send_to`: **only** `239.255.255.250:1900` and `[ff02::c]:1900`; `recv_from`: **only** from a gateway of class `Private`, `UniqueLocal` or `LinkLocal`, never a metadata address, for this arm only; the call takes an outgoing interface (`IP_MULTICAST_IF` / `IPV6_MULTICAST_IF`) | `wardenlens-egress` (#349), cli doctor (#386) | an arm of the pass list beside WS-Discovery's `239.255.255.250:3702` (ADR 0014 section 4.6 carries this arm) |
| outbound to a camera at a `Cgnat` or `TailnetV6` address | every mode (owner ruling of 2026-12-12), **treated like a LAN camera** (ADR 0014's own design, section 2.2 there) | the camera peer classes include `Cgnat` and `TailnetV6` | camera drivers | nothing in this ADR restricts it; ADR 0013's exclusion of the Tailscale ranges is for the staging restream upstream only, a different purpose |
| config keys | `remote.access`, `remote.proxy_listen`, `remote.allow_unprivileged_proxy_port`, `remote.tailscaled_socket`: `NO_EGRESS_KEYS`; `api.allow_public_bind`: `MODE_GATED_KEYS` at `full` | | #347, #374 | the key-list test of ADR 0014 section 6 |

Any other internet exposure needs `full`. **ADR 0015 section 3 is authoritative for the tailnet, arrival and bind rows, and ADR 0014 carries them; `LinkLocal` is decided by ADR 0014 section 2.1.**
(The first draft said "where this ADR and ADR 0014 disagree, ADR 0014's inbound table wins"; that sentence is withdrawn, because ADR 0014's first-round table admitted a tailnet source by address.)
A comment on #345 carries these rows (posted by the controller with this ADR's merge).

**Contradictions found in round 1, and how each is resolved.**

| # | contradiction | resolution |
|---|---|---|
| 1 | ADR 0014 admitted class `Tailnet` (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`) **by address** on every listener in every mode; this ADR refuses a direct tailnet source off a tailnet-bound listener below `full` (owner Q3, "by arrival") | by arrival; ADR 0014's revision carries tables A and S |
| 2 | ADR 0014 called binding the tailnet interface "the recommended remote path"; this ADR chose serve to a loopback listener | serve is recommended, the direct bind is only the Headscale fallback (L5); ADR 0014's revision says so |
| 3 | ADR 0014 admitted `tailscale serve` through `api.trusted_proxies` as `Loopback` with the forwarded address classified | refused: with `remote.access = "tailscale"` a loopback `trusted_proxies` entry is a config error and the proxy listener never reads forwarding headers (section 4) |
| 4 | ADR 0014 refused a wildcard covering a public address "at config load" and repeated "no public or wildcard bind below `full`" | config load reads no interface: the wildcard is judged at serve start, by what it covers, by a pass-list (section 2) |
| 5 | different class vocabularies for #358 (`Cgnat`, `TailnetV6`, `Refused`, `LinkLocal` here; `Tailnet`, `Special`, `Private` there) | one classifier, `classify -> BindClass`, with this ADR's two added classes; ADR 0014 section 2.1 adopts the names |
| 6 | `169.254.169.254` was `Special` (refused) there and `LinkLocal` (admitted) here | `LinkLocal` is refused as a peer and as an egress target in every mode (ADR 0014 section 2.1); the peer-table row "source `LinkLocal`: admit" is changed to refuse; a link-local bind admits no link-local peer; ADR 0008's default `live.local_networks` link-local entries become unreachable (cosmetic) |
| 7 | ADR 0014 E16 required the UPnP reply to be `Private`; this ADR accepted `Private` or `LinkLocal` from any responder | the reply must come from the default route's next hop, of class LAN or `LinkLocal` (the one `LinkLocal` exception: ADR 0014 gives the health probe, row E4, none) and never a metadata address |
| 8 | ADR 0014 listed `api.*` as no-egress; this ADR makes `api.allow_public_bind` a `MODE_GATED_KEYS` row at `full` | ADR 0014's config table carries the row (it already does); `remote.*` are no-egress |
| 9 | a wildcard verdict with no row for a covered `Refused` address, and v4 and v6 `Public` built differently (`2620:4f:8000::/48`) | a pass-list for the verdict and for the per-connection local address; `Public` built the same way for both families (section 3) |
| 10 | peer-table rows overlapped (source `Private` with local `Public` matched both an admit and a refuse row) | explicit precedence: tables A, S and L, a refusal wins, every class named (section 3) |
| 11 | a trusted LAN proxy's forwarded client address: ADR 0014 says "classified by the same tables", this ADR's first rounds said the live class only | rule F: the same tables, as a post-header 403 below `full` (section 3) |

**ADR 0014 row-by-row check (re-read at `a53c4d8`, the local worktree of branch `docs/345-adr-0014-operating-modes`, on 2026-12-13; merged as commit `613c2c0`, PR #689).** Sections 2.1, 2.2 (E1, E2, E15, E16), 3 and 6 agree with this ADR's sections 2, 3, 4 and 6: the classes and sets, arrival, table A deferred to this ADR, tables S and L, rule F including the undeterminable client, the funnel refusal and abort, the four inputs, every-gateway UPnP and the `LinkLocal` refusal. **No remaining differences (#694, re-read on 2026-12-31):** ADR 0014 now carries the four items this list held: the `doctor_upnp` arm with its outgoing interface (section 4.6), the causes of `WildcardUnjudged` (section 3), the attribution of Q7 (its table of rulings), and the funnel flag with the separate finding (section 3).

**Forward note, no row changes:** ADR 0014 names no doctor finding for the userspace hazard; if it ever names one it must say `remote_userspace_hazard` or `remote_userspace_netns` and that the hazard, not the deployment, decides the severity.


### 13. Dependencies (SEC-8)

**None.** The probe uses `hyper` (client, http1), `hyper-util` and `tokio` (`net`, `UnixStream`) and `serde_json`, all already in the cli; interface and route
enumeration reads `/proc` with `std`; the UPnP check uses the `Connector` of ADR 0014 and a hand-written scanner (section 11). `cargo deny` expectations: `Cargo.lock` unchanged, no new licence, no advisory. If a later task prefers an
interface crate (`if-addrs`, not in the tree) it needs its own SEC-8 review. No crate is installed for this ADR.

### 14. Downstream table

**One owner per item.** An item appears in exactly one row as its implementing task; other rows only consume it.

| task | takes from this ADR | status |
|---|---|---|
| **#373** core classifier | `TailnetV6` and `Public` classes (section 3), edges of both ranges and of the special-purpose list, IPv4-mapped rows, reference test for each, `check_bind` regression rows. **Required table rows:** every registry entry and both neighbours; v4 and v6 `Public` built alike; the six internet-reachable registry blocks (`192.31.196/24`, `192.52.193/24`, `192.175.48/24`, `2001:3::/32`, `2002::/16`, `2620:4f:8000::/48`) are `Refused`; `::ffff:0.0.0.0` is `Unspecified` and covers IPv4 only | planned; scope grows by `Public` |
| **#374** `[remote]` config | section 6 keys; **one test per error variant**: `ProxyListenConflictsApiListen` (same address, `0.0.0.0:P`, `[::]:P`, and the accepted different port), `RemoteNeedsHttpsOrigin`, `ProxyPortUnprivileged` (a pure function of the port and a fake sysctl value: the value 0 refuses 444, 1024 accepts it, an unreadable value counts as 0, a value above 444 accepts it), the stale acknowledgement key (both ways), `TailnetNetworksIncomplete` (empty list, one prefix missing, both present plus an extra entry), `TrustedProxyLoopback`, the stale `allow_public_bind`; the **corrected example comment** in `config.example.toml` | planned |
| **#375** bind refusal | the bind table and messages of section 3 (static rows at config load), the wildcard verdict function of section 2 (pure, takes the interface list; applied at serve start by #381). **Required table rows:** the full power set of the nine classes as covered sets, times mode, `allow_unspecified_bind`, `allow_public_bind` and list state (readable, unreadable, over cap); named rows `{Private, Refused}`, `{Loopback, Private, Refused}`, `{Public, Refused}` (refused as `WildcardCoversRefused` in every mode), the empty set (`WildcardUnjudged`), **prefix local routes (section 2): a real-shaped `Local:` table with `127.0.0.0/8 host LOCAL`, a private `/32` and a tailnet `/32` accepted; a `Public` prefix (row 3); a `Refused` prefix (row 2); a spanning prefix such as `0.0.0.0/1` (`WildcardUnjudged`); a leaf with two suffix lines (`/8 universe UNICAST`, then `/8 host LOCAL`) and a `/24 link LOCAL` prefix, both counted; `docs/config.docker.toml` still accepted over the real-shaped table**, and `0.0.0.0`, `::`, `::ffff:0.0.0.0` with `IPV6_V6ONLY` on and off; one test per variant `BindNeedsMode`, `WildcardCoversRefused`, `WildcardUnjudged`, `BindNeedsKey`; `config.docker.toml` stays valid in the default mode | planned, no longer blocked |
| **#376** `RemoteState` | the five wire values and the pass-list mapping (section 10) | planned |
| **#377** health | `"remote"` field, unauthenticated | planned |
| **#378** exposure assess | the finding ids of section 11 | planned |
| **#379** doctor | section 11, `/proc` adapters (interface list, route tables, the unprivileged-port sysctl), no crate; the interface list is shared with #381's wildcard judgement; **the unicast dial counter is 0 to every address that is not a gateway of the fake route table** (the SSDP multicast datagrams are exempt and asserted separately); interface-name and TUN-by-type adapters (`/proc/net/dev`, `/sys/class/net/<if>/tun_flags`) with table rows: **an IPv4-only TUN interface**, an IPv6-disabled namespace with a TUN interface and **a custom TUN name** (each holding an own `TailscaleIPs` address: no finding), no TUN interface, an over-cap file, an unreadable sysfs with `tailscale0` as the fallback; **the severity grid** deployment (host, sidecar) x `remote.allow_unprivileged_proxy_port` (set, unset) x loopback in the effective `live.local_networks` (listed, default list, absent) x probe outcome (`up`, `stopped`, `socket_missing`, `refused`, `timeout`, `unknown`, `login_required`, starting) x TUN test (present, absent, unknown), asserting the hazard alone decides: absent TUN and loopback covered is `remote_userspace_hazard` (error, exit 2), absent TUN without loopback is `remote_userspace_netns` (warn), only a `stopped` outcome lowers both to info, a present TUN gives neither, an unknown one gives `remote_userspace_unknown`, and deployment and the key never change the result; **`remote_not_applicable` when neither the exact proxy address nor the exact `api.listen` address listens in a synthetic `/proc/net/tcp` or `tcp6`, and `remote_proxy_bind_failed` when `api.listen` alone does**; the `upnp_unknown` reason codes; the funnel findings `funnel_enabled` and `funnel_target_not_proxy` (below `full` and in `full`); the `remote_acl_*` findings call the packet-filter read of #380; the route parser rows of section 11 (little-endian and big-endian, ECMP, v4 and v6 combined); **round-5 rows:** the merged-trie `Local:` fixture of section 2 (lines `0.0.0.0/0 universe UNICAST`, `/16 link UNICAST`, `/32 link BROADCAST`, `+--` nodes, plus `127.0.0.0/8 host LOCAL`) gives no `unknown`; **userspace plus a foreign tun or tap device (no tailnet address) gives `remote_userspace_hazard`**, and so does one whose `100.64.0.0/10` address is not in `TailscaleIPs` (`remote_userspace_unknown` when the status gave none); **a TUN device with no tailnet address in `NeedsLogin` and while starting keeps the error**; the **lowering rows**: probe outcome `stopped` lowers to info, while **a userspace tailscaled on a non-default socket with the default configuration (the default socket is missing)**, a wrong socket path, a refused connection, a timeout, a failed proxy bind (wire value `down`) and `unknown` keep the error or warn; **namespace applicability by exact address**: the proxy address listening, `api.listen` listening alone (`remote_proxy_bind_failed`), neither (`remote_not_applicable`), and an unrelated process on the same port number but another address (not applicable); `doctor --only-upnp` skips every namespace-bound check and reports a TCP mapping to this host on any port at warn; the funnel findings `funnel_enabled`, `funnel_target_not_proxy` and `funnel_other_port` from the three independent outputs | planned, amended |
| **#380** probe | section 10: status and funnel-state reads, hyper over `UnixStream`, caps, over-cap `unknown`, **the packet-filter read behind `remote_acl_not_443_only` (U20, called by #379)**, the status-body rules (a type with only `BackendState` and `TailscaleIPs`, no body or address in any log or error), **the change of `lowers_userspace_hazard` in core (section 4 point 6)**, a test asserting the method of every request, packet-filter read included, is `GET`; **the three independent outputs and target normalisation (section 10), a table over synthetic serve configurations: a mixed config (`/` to the proxy port, `/raw` to `api.listen`) sets the flag `true` and raises `funnel_target_not_proxy`; a funnel handler on a non-Wardenlens port of this node raises `funnel_other_port` only; the node's own LAN and bridge address with the `api.listen` port and with the proxy port raises `funnel_target_not_proxy`; normalisation rows for `localhost:444`, `127.0.0.1:444`, `127.0.0.2:444`, `[::1]:444`, a bare `444`, `http://`, `https+insecure://`, a TCP-forward handler, and the `unknown` rows, never `false` or `no`: a host that is not on this node, a LAN address with an unreadable interface list, a unix-socket path, an unknown scheme, a bad port, an unreadable shape, an unknown field at the top and inside a handler, and each of the target rows beside a handler that already sets an output** | planned |
| **#381** serve | refusal before bind, the wildcard judgement of section 2 and its 30 s reporting timer, **reads the namespace's `ip_unprivileged_port_start` and applies `ProxyPortUnprivileged` before the bind**, probe start, the userspace-networking warning and, **when the hazard of section 4 point 3 holds, one `error` log line from the first probe result, not at start (no refusal)**, the `funnel_target_not_proxy` `error` line, the real-shaped `Local:` rows of section 2, warnings. **It does not start the proxy listener (P1 does)** | planned |
| **#382** classifier | rescoped: input `Arrival`, the rows of section 4, the `Tailscale-*` presence marker, the `Loopback` rule via `live.local_networks`; **rule F (the forwarded client of a trusted proxy: post-header `403 forwarded_client_refused`, table rows for every forwarded class and mode, **and for the undeterminable cases: a junk `X-Forwarded-For` entry, `MAX_FORWARDED_ENTRIES` plus one entries, 32 padding entries plus an appended public address, `Forwarded` present, `X-Real-IP` alone: each refused below `full`, admitted in `full`**)**; no reliance on `X-Forwarded-For` for `TailnetProxy` | planned, rescoped |
| **#383** fake proxy test | the proxy sends the headers **and** a case with none (U1), both classed `Remote`; forged `X-Forwarded-For` straight to the primary listener is `Remote`; identity header without a token is `401` | planned |
| **#384** compose sidecar | decision 7: TUN, `NET_ADMIN` and `/dev/net/tun` on the tailscale service only, a sidecar config with no loopback entry in `live.local_networks` and `remote.allow_unprivileged_proxy_port = true`; published address never `0.0.0.0`; **a static test that the volume shared with wardenlens is not the state volume**; no funnel entry; serve target port equals proxy port; **the profile service `wardenlens-doctor-upnp` of section 11, with a static test of each property listed there** | planned, no longer blocked |
| **#385** guide | sections 9 (the mandatory 443-only rule), 11 (manual scan), 8, 7 H (the systemd capability snippet, `cap_add: [NET_BIND_SERVICE]` for `network_mode: host`, **TUN required on a host, no `ProcSubset=pid` in the unit (it makes the sysctl unreadable and forces the acknowledgement key), never make the wardenlens user `tailscaled`'s `--operator`**), neutral node name, host firewall hint, phone setup; **a LAN reverse proxy in `api.trusted_proxies` must send `X-Forwarded-For`, not RFC 7239 `Forwarded` (for example HAProxy `option forwarded`), because rule F refuses a `Forwarded` header below `full`**; the sidecar owner's UPnP command of section 11 | planned |
| **#386** UPnP | section 11: the default-route gateway, link-local zone rule, bounds, the one read action, fault 713, finding ids, hand-written scanner, all traffic through the `Connector`; the ADR 0014 row. **Required scanner rows (hostile corpus, each with a hang guard):** billion laughs and external entity (`<!ENTITY`), `<!DOCTYPE` in a comment and in CDATA (refused by design), depth 16 accepted and 17 refused, 2000 nodes accepted and 2001 refused, text 256 and 257 bytes, invalid UTF-8 and NUL, BOM accepted, `<?xml` at offset 0 accepted and after whitespace or mid-document refused, `encoding="UTF-16"` refused, another processing instruction refused, a comment with `--`, unterminated comment, CDATA and tag, a second root, a `<` in a tag, **a quoted attribute value containing `>` (the tag does not end there) and an unterminated quote**, a `controlURL` with a query, a space, CR, LF, a control byte, a relative path, and a bad `%` escape, and the SOAP fault as an **HTTP 500** with errorCode 713 (complete), 714 and 401 (incomplete) and a 500 with a refused body; **a router with both a `WANIPConnection` and a `WANPPPConnection` service, mapping only in the second (the worst result wins)**; a table of exactly 127 entries (complete) and of 128 with no 713 (`upnp_unknown`, truncated). **Required gateway rows:** no default route, a non-LAN gateway, **each of the four metadata addresses as the next hop (`gateway_not_lan`, no datagram and no connect)**, a rogue responder at another address (dropped), a rogue answering fault 714 at index 0 (`upnp_unknown`, never clean), link-local with the wrong zone and with no zone, **two equal-metric default routes **on different interfaces (one datagram per search target per family per interface (two targets))** (both queried, the worst wins), an IPv4 and an IPv6 gateway whose results differ**, the route gateway field in little-endian and big-endian synthetic rows; **`doctor --only-upnp`**; the Connector requirements of section 11 and the row of section 12 | **planned again** (owner ruling Q4) |
| **#349** (ADR 0014) datagram path | the `doctor_upnp` arm and the outgoing-interface argument of `Connector::datagram` (section 11, section 12 row) | amended |
| **#387** cert reload for `tailscale cert` | option A holds no tailnet certificate; ADR 0009 section 8.6 already reloads a replaced file | **not planned** |
| **#388** back-references | 0008 section 8, 0009 sections 5.3, 8.1, 8.7, 8.8 and risks 5, 9, 0014 inbound and mode tables (and the HSTS amendment of decision 1) | planned |
| **#389** owner verification (`agent:human`) | **the only owner of the measurements M1 to M26**, including the **443-only ACL acceptance check in both TUN and userspace modes (M11)**, before #383 is accepted | planned |
| **#353** health probe (ADR 0014 row E4) | a link-local `api.listen`: `wardenlens health` reports `health_unreachable_link_local` and makes no connect (table S would refuse it) | amended |
| **#358** inbound gate (epic #343) | tables A, S and L of section 3, the arrival kinds, the `LinkLocal` refusal. **Required table rows:** the full product arrival (2) x source class (9) x listener class (9) x local-address class (9) x mode (4) x `allow_public_bind` (2) x funnel reading (`true`, `false`, `unknown`; only table A reads it) against a literal copy of the tables (never the function under test); named cases: LAN peer (`Private`) with `Public` local address on a wildcard refused; tailnet source on a wildcard (`Cgnat` source and local, listener `Unspecified`) refused below `full`; `Private` peer with a `Refused` local address on a wildcard refused; the overlap of an admit and a refuse row refuses; a `LinkLocal` source refused in every mode, **the host's own connection to a link-local `api.listen` included**; a `TailnetProxy` connection with a non-`Loopback` source refused in every mode; a `TailnetProxy` connection refused below `full` with funnel `true` and admitted with `unknown` and in `full`; **a funnel flip to `true` over an open `TailnetProxy` connection (the next request is refused) and over an upgraded WebSocket (closed), below `full`, and neither in `full`**; a `Public` source on a private bind in `full` admitted without `allow_public_bind` | amended |
| **#295** TLS listener | no change; the cert reload of ADR 0009 section 8.6 stays | unchanged |
| **#329** compose and runbook (epic #343) | Docker wildcard per section 2 (unchanged config), staging not exposed (ADR 0013 section 2), ADR 0016 row 23 | amended |
| **#347** mode ceiling | `MODE_GATED_KEYS` row `api.allow_public_bind` (section 6); the `remote.*` keys in `NO_EGRESS_KEYS` | amended |
| ADR 0008 core classifier (#406, merged) | extended by #382 | amended |
| **P1 (new): proxy listener and arrival** | the accept loop starts `remote.proxy_listen`, tags the connection `TailnetProxy`, **owns the ADR 0009 section 5.3 change** (its own soft peer key, section 4), HSTS unconditional on that listener, **the failed-bind behaviour of section 7 H (occupy the port: `serve` keeps answering on the primary listener, health `remote: down`, a retry binds when the port is freed)**, **the funnel refusal at accept and per request and the abort of open connections on a flip (tests: a flip over an open keep-alive proxy connection, which then answers `403 funnel_refused`, and over an open WebSocket, which is closed)**, the non-`Loopback` refusal of table A, **the bind retry re-reading the sysctl and re-applying `ProxyPortUnprivileged` on every tick (a test with a sysctl lowered between ticks)**, **the narrowing of the ADR 0009 section 5.3 full-address key to direct tailnet sources on a tailnet-bound listener**, the privileged-port bind error | proposed ticket |
| **P2 (new): sensitive headers** | `Tailscale-User-*` and `Tailscale-App-Capabilities` in the sensitive set; never logged | proposed ticket |

## Consequences

Easier: no certificate or key for tailnet access; no public port; the class of a tailnet peer is a property of a listener, not a header; the LAN never
depends on tailscale. Harder: one more listener and key; a wildcard needs an interface read at start; a tailnet peer cannot use HTTP live; **two decisions rest on unmeasured facts, U3 and U4
(tailnet live video, with the fallbacks of decision 1); the sidecar, the probe and the fallback rest on U7, U9, U15, U16 (severity of warnings and the hazard error only) and U21, the Headscale bind L5 on U10, and the 443-only ACL claims and R13 on U22**; the rest degrade safely (the "depended on" column of the unmeasured table).

**Residual risks**

- **R1** a local process (host install) may connect to the proxy listener and forge any header; it is classed `Remote` and must authenticate; it can also hold the proxy key's single in-flight login slot, so tailnet logins answer `503` for a few seconds (the key is soft, section 4); in the sidecar the namespace holds no such process.
- **R2** serve pointed at the primary listener, tagged client: classed by the loopback address. **A funnel handler pointed at the primary or LAN listener is the same path** (no `Tailscale-User-*` headers, `Direct` from a `Loopback` or `Private` source, `Local` on a host): it is detected when the serve configuration is readable (`funnel_target_not_proxy`, error below `full`) and **not seen when it is unreadable**; the policy (no `funnel` attribute) is the control.
- **R3** tailscaled may open its own UDP mapping on the router (U13); the owner reads the router and the scan result.
- **R4** the node's name is published to Certificate Transparency (F4, U14); use a neutral name.
- **R5** Headscale direct bind: the weak host model and an unproven address assignment (U10).
- **R6** a tagged node never expires; **stolen node state lets the thief run a node that serves `nvr.<tailnet>` with a valid certificate and phish the owner's credentials**, and the tailnet policy admits the owner's devices to it as it would to the real node; the node stays valid until the owner removes it. Controls: the state volume is `0700`, a secret, excluded from backups and never shared (decision 7); the owner removes a lost node at once and changes the passwords typed into it.
- **R7** `up` does not prove the serve mapping.
- **R8** unauthenticated `remote` field.
- **R9** a container cannot see where the host publishes its port or the host's public addresses; the compose default, the source rule and the manual scan cover it.
- **R10** the shared tailnet login key (ruling Q2), soft: one slow tailnet login can make another answer `503` for seconds; no 15-minute lock-out.
- **R11** a `Cgnat` address on an interface is counted as tailnet by the wildcard judgement.
- **R12** the UPnP check is blind inside a bridge container (it reports `upnp_unknown`, reason `no_answer`; run it on the host network, section 11), to UDP, static and IPv6 pinhole mappings, and to a router behind a default gateway; **a LAN host that spoofs the gateway's address (ARP or neighbour-discovery spoofing) can answer the SSDP and SOAP requests and show a clean table: the source check stops other hosts, not a spoofer; the manual external port scan is the proof.**
- **R13** the userspace fallback: a plaintext login from a netstack-originated loopback peer passes `insecure_transport`, and that peer shares the soft loopback key (section 4). **When the effective `live.local_networks` covers loopback (always on a host, where the owner's browser needs it) userspace networking is unsupported and the peer would be `Local` (plain HTTP, HTTP live, every loopback port reachable from the tailnet): the mandatory 443-only ACL is the only control there**; doctor reports the hazard at error level and `serve` logs it, but `serve` cannot tell the peer from the owner's own browser and does not refuse. In a sidecar with the default loopback-free list the ACL plus that list are the controls.
- **R14** a compromised Wardenlens with the shared LocalAPI socket can send mutating requests (U25): it can repoint serve, log the node out or change routes; it cannot read the node key **provided the shared volume is not the state volume** (#384's static test); on a host install, making the wardenlens user `tailscaled`'s `--operator` grants the same mutations and is forbidden by the guide (M25).
- **R15** squatting of the proxy port on a host install, narrowed (section 7 H): the sysctl is read at serve start, so what remains is the acknowledgement key, root and any process holding `CAP_NET_BIND_SERVICE`; the long-term fix is a unix-socket target with a peer-credential check (U6).
- **R16** a router that source-NATs a port forward delivers an internet client from a `Private` address, so table S admits it; the controls are the UPnP check and the manual scan (section 3).
- **R17** funnel turned on is admitted at the proxy listener from the moment it is turned on until the next probe tick (at most 15 s); after the tick new connections and every request on open connections are refused and open connections are aborted (section 1). Funnel left `unknown` (U9 unreadable) is never refused, and a funnel handler on another Wardenlens port is only detected (R2); the policy (no `funnel` attribute) is the primary control. Whether funnel traffic arrives on the proxy listener at all, and whether it carries a marker, is U17.
- **R18** IPv6 prefix local routes are not read by the wildcard judgement (section 2): a wildcard may be accepted although a hidden IPv6 prefix covers a public range; table L still refuses each connection to such an address, so the loss is reporting only.

## Owner rulings of 2026-12-12 and 2026-12-13 (answers to this ADR's questions)

| id | question | ruling | where |
|---|---|---|---|
| Q1 | wildcard below `full` and the Docker bridge | 2026-12-12. Verbatim: "I think the wording has got corrupted, the original idea was to listen to internal IP ranges and tailscale, except if the user has configured public address and direct visibility. So recommended configuration is internal IPs only and tailscale, but project must support old fashioned web page as well if someone wants that." Follow-up: "Yes, public needs full". Internal IPs and the tailnet in every mode; a public address, or a wildcard that covers one, is an explicit opt-in with TLS and needs `full`; a wildcard over only private or tailnet addresses is fine. Options A, B and C of the first draft are dropped. | sections 2, 3, 6 |
| Q2 | the throttle key behind serve | 2026-12-12. Accept the shared proxy key (specified as soft in round 2) | section 4, R10 |
| Q3 | direct `Cgnat` and `TailnetV6` sources | 2026-12-12. By arrival, as drafted | sections 3, 4 |
| Q4 | UPnP detection | 2026-12-12, **changed**: implement it in `wardenlens doctor`, any mode, LAN only, run only when doctor is run | section 11, 12; #386 planned |
| Q5 | documented default deployment | 2026-12-12. The sidecar is the default, the host install the alternative | section 7 |
| Q6 (R-A) | sidecar networking | **2026-12-13**, the owner's comment on #372 ("Owner rulings, 2026-12-13 (chooser, during ADR 0015 round 1)"), verbatim: "**Sidecar networking: TUN by default.** The compose sidecar runs tailscaled in TUN mode, with `NET_ADMIN` and `/dev/net/tun`. Userspace networking is allowed only as a documented fallback, and doctor warns about it. Reason: in userspace mode, tailscaled forwards any tailnet port to 127.0.0.1 on the same port, which exposes the plain-HTTP listeners to the tailnet as local peers." **Not part of the ruling (this ADR's own design decisions, not owner rulings): doctor's finding goes beyond the ruling's "doctor warns about it": it is an error (exit 2) when the hazard of section 4 point 3 holds and a warning otherwise;** the mandatory 443-only ACL and its #389 acceptance check (section 4, point 1, the fix for the round-1 findings S1 and A1), detection by TUN type, the hazard-based severities, and where doctor runs. | sections 4, 7, 11; U15, U16; R13 |
| Q7 (R-B) | host install, proxy port | **2026-12-13**, the same owner comment, verbatim: "**Host install: privileged proxy port.** On a host (non-sidecar) install, the proxy listener defaults to a port below 1024, using systemd socket activation or a granted capability, so an unprivileged local user cannot squat it while Wardenlens is down. Otherwise this is recorded as a residual risk." **Not part of the ruling (this ADR's design decisions):** the capability was chosen and socket activation is not chosen for v1, the default `127.0.0.1:444`, the serve-start sysctl read and its fail-closed reading, and the acknowledgement key. | sections 6, 7 H; R15 |
| ADR 0014 consistency | a camera at a tailnet address | 2026-12-12. Allowed in every mode ("treated like a LAN camera" is ADR 0014's design, not the ruling) | section 12 |

## Owner actions

Run M1 to M26 on the real host (section 15) and record pass or fail only. Choose the image digest and the node name.

## Measurements to run, and sources (section 15)

| id | what to observe (synthetic or the owner's own node; record pass/fail only) | decides |
|---|---|---|
| M1 | do `X-Forwarded-For`, `-Proto`, `-Host` reach the backend | a later amendment of ruling Q2 |
| M2 | `Host` as received; whether HSTS is added by serve | none (HSTS is unconditional on the proxy listener) |
| M3 | a `wss` upgrade through serve | **decision 1 fallback** |
| M4 | a long streamed response is flushed frame by frame | **decision 1 fallback** |
| M5 | h2 to the browser; h1 or h2c to the backend | none |
| M6 | a unix-socket proxy target | a future proof of the proxy (R15) |
| M7 | serve under TUN **and** under userspace networking | decision 7, point 2 |
| M8 | the image's variables, a key read from a file, the serve configuration as a file | decision 7, points 5 and 6 |
| M9 | the LocalAPI path, request, `BackendState` strings, `TailscaleIPs`, every field name of the serve configuration, the serve and funnel-state read | sections 10, 11 |
| M10 | the IPv6 range and that a node cannot pick its address | R5 |
| M11 | the policy example, default deny, `tests`; **acceptance: from a test device, every port of the node except 443 is refused, the primary and proxy ports included, in TUN and in userspace mode** | section 9; section 4 (this ADR's decision) |
| M12 | `openssl s_client -groups X25519MLKEM768 -connect <host>:443` (OpenSSL 3.5 or newer): "Negotiated TLS1.3 group" | ADR 0016 row 23: **not observed** |
| M13 | the router's mapping table after tailscaled starts | R3 |
| M14 | Headscale: serve, `cert`; CT of serve certificates | section 8 |
| M15 | under userspace networking, connect from a tailnet device to a port of the node's tailnet address that the node listens on at `127.0.0.1` only; under TUN, the same (expected: refused) and, under TUN, the source address a tailnet peer presents to a listener on the tailnet address (expected: its tailnet address, never loopback) | U15; decision 7, section 4 |
| M16 | the name of the TUN interface under TUN, by default and with a custom `tailscaled --tun=<name>`, that `/sys/class/net/<name>/tun_flags` exists for it and that it carries one of the status's `TailscaleIPs`; what the TUN interface and the `TailscaleIPs` list hold in `NeedsLogin` and while tailscaled starts; the same observations under userspace networking with a foreign tun or tap device present (it must not count, with a `100.64.0.0/10` address of its own too); that stopping tailscaled removes the interface | U16: the doctor's detection |
| M17 | whether funnel traffic reaches the proxy listener like any tailnet request, whether a request through funnel carries a header or source that differs from a tailnet request, and whether serve reuses one backend connection for several clients | U17: a later refusal below `full`; R17 |
| M18 | the size of the status answer on a large tailnet; a narrower LocalAPI endpoint | U18: section 10 |
| M19 | the SOAP fault code the owner's router answers for an index past the end of the mapping table | U19: section 11 |
| M20 | whether the LocalAPI shows the node's packet filter | U20: `remote_acl_not_443_only` |
| M21 | the exact capabilities and devices the image needs under TUN | U21: #384's static test |
| M22 | a tailnet device with no rule for port 443 cannot reach serve and that the peer-to-node leg is encrypted | U22; R13 |
| M23 | the names and output of `tailscale serve status`, `tailscale funnel status` and the `up` login URL | U23 |
| M24 | whether tailnet traffic is relayed by DERP when peers cannot connect directly | U24 |
| M25 | which LocalAPI mutations the socket permits for the sharing user and what `--operator` grants | U25; R14 |
| M26 | `docker compose run --rm wardenlens-doctor-upnp` beside a running sidecar: it starts, needs no key file, and the LAN's router answers it | U26; section 11 |

Sources (read 2026-12-12 by the controller): K1 https://tailscale.com/kb/1312/serve; K2 https://tailscale.com/kb/1242/tailscale-serve;
K3 https://tailscale.com/kb/1153/enabling-https; K4 https://tailscale.com/kb/1080/cli; K5 https://tailscale.com/kb/1223/funnel;
K6 https://tailscale.com/kb/1015/100.x-addresses; K7 https://tailscale.com/docs/reference/kernel-vs-userspace-routers;
K8 https://tailscale.com/docs/features/access-control/auth-keys; K9 https://headscale.net/stable/about/features/ and https://github.com/juanfont/headscale.
