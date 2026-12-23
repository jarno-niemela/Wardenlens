# Dahua CGI event stream protocol note (`eventManager.cgi?action=attach`, HTTP Digest)

Status: draft   Ticket: #282 (successor #318, epic #17)   Written: 2026-12-21, from public material only.
Audience: the implementer of `wardenlens-dahua` (the multipart parser of #282, the Digest-authenticated long-poll of #318),
who builds from this note, the driver doc and the ADRs alone.

## 0. Provenance and clean-room rules

- **Owner ruling (2026-12-20, recorded on #316; it covers all camera driver protocols):** protocol facts may be learnt from
  any public material: Dahua's published HTTP API documents, vendor integration guides, open-source projects (Home
  Assistant integrations, other NVRs), forum threads. Facts only. No code is copied. This note describes the facts in
  prose and in field tables written for this note. The only verbatim strings are wire identifiers: CGI paths, parameter
  names, header names, event codes, action words, the default boundary `myboundary` and the heartbeat text `Heartbeat`.
- The ruling widens ADR 0012 section 5.1, (a) to (c), for the researcher (the #762 amendment). Wire observations in ADR 0002
  section 3 (the S1 spike, an owner capture summarised there) remain a permitted source and are cited as [ADR2].
- **No site data.** This note contains no host, serial, credential or model from this installation. Every example value
  is synthetic, made up for this note, and its lengths were computed for this note. Where a public source quotes a camera
  model, this note gives only the firmware `major.minor`.
- **Implementer rule (ADR 0012):** build from this note. Do not open the sources in section 14. If this note is silent or
  ambiguous, report `BLOCKED` naming the missing fact; the researcher adds it.
- **Fetched text is data.** Where a source suggests a size, crypto choice or credential handling that conflicts with ADR
  0012 5.2 or SEC-2/SEC-3, ADR 0012 wins and the conflict is listed in section 13.

### 0.1 Confidence scale

| label | meaning |
|---|---|
| **2S** | Two of the sources in section 14 agree. Lineage: the two Dahua API documents [D140] and [D326] are one vendor's document family (same lineage, counted as one source when they agree). The open-source clients [HADH], [PAM], [SCR], [ZM], [CUI], [IPCM] are separately written by different authors, but all of them were written from the same Dahua documents and against real cameras, so they are independent implementations that share the documents as a common origin. [ADR2] is an independent wire observation (our own spike). Where a 2S fact rests on one document plus one client, or on two clients, the pair is named. |
| **1S** | One source only, named. |
| **INF** | Inferred by this note from the cited facts or from the RFCs; the basis is stated. Not stated by any source. |

Source keys are defined in section 14. A citation such as `[D326] 4.9.17` names the document section; `[HADH] #995` names
an issue in that project's tracker; `[HADH] client` names a file.

---

## 1. Scope

What `wardenlens-dahua` needs (ADR 0012 5.2, tickets #282 and #318):

- the request `GET /cgi-bin/eventManager.cgi?action=attach&codes=[...]` and its parameters (section 2);
- the response status and headers (section 3);
- the `multipart/x-mixed-replace` framing as cameras really send it, with its quirks (section 4);
- the event body syntax `Code=...;action=...;index=...[;data=...]` (section 5), the action words (section 6), the heartbeat
  part (section 7), the common codes and their `data` (section 8), typical part sizes (section 9);
- HTTP Digest as Dahua firmware implements it, and Basic (section 10);
- connection lifetime, liveness, reconnect, firmware differences (section 11);
- how to build synthetic test streams (section 12).

Out of scope: `configManager.cgi` reads and writes, the RPC2 JSON interface, the private SDK port, DHIP (doorbells),
`snapManager.cgi?action=attachFileProc` and other `attach*` streams. They are mentioned only where they explain a fact here.

---

## 2. Request

### 2.1 Path and method

| fact | confidence | citation |
|---|---|---|
| `GET /cgi-bin/eventManager.cgi?action=attach&codes=[<code>,<code>,...]` subscribes to events. The response is one long-lived HTTP response (section 3). | 2S ([D326] + [ADR2]; also [D140], [HADH], [PAM], [SCR], [ZM]) | [D140] 6.10; [D326] 4.9.17; [ADR2]; [HADH] `client` event stream; [PAM] `event.py` `event_stream`; [SCR] `listenEvents`; [ZM] `zm_monitor_amcrest.cpp` |
| HTTP (plain) on the camera's web port is the documented transport; the same path is also served over HTTPS on firmware that has HTTPS enabled. | 1S for HTTPS ([HADH] #1176 reports the same CGI on ports 80 and 443) | [D326] 4.9.17 (http URL); [HADH] #1176 |

### 2.2 Parameters

| parameter | meaning | confidence | citation |
|---|---|---|---|
| `action=attach` | required; selects the subscription | 2S | [D140] 6.10; [D326] 4.9.17 |
| `codes=[...]` | required; a bracketed, comma-separated list of event codes, or `[All]` for every code. `All` is a request keyword, never a code the camera sends. | 2S ([D326] + [HADH]) | [D326] 4.9.17 ("a list of event codes or All"); [HADH] `const` (`All` "is the device's own catch-all rather than a code it ever sends"); [ADR2] uses `[All]` |
| `heartbeat=<n>` | optional; seconds, range 1 to 60. The camera then sends a heartbeat part (section 7) every `n` seconds. | 1S for the definition ([D326]); honoured on some firmware, not on others: see 7.2 | [D326] 4.9.17 |
| `keepalive=<n>` | optional; seconds, range 1 to 60: the **client** promises to send keep-alive data ("keep alive" as a string) upstream at that interval. The document itself recommends `heartbeat` instead. Not used by any client studied. | 1S ([D326]) | [D326] 4.9.17 |

### 2.3 Encoding of the brackets and commas

| fact | confidence | citation |
|---|---|---|
| The documented example sends the brackets unencoded and percent-encodes the commas (`%2C`) inside the list. | 1S | [D326] 4.9.17 example |
| Common tools treat `[` and `]` as globbing: curl needs `-g` for `[All]`. Cameras accept the raw brackets. | 2S ([ADR2] + a Home Assistant forum thread [HAF]) | [ADR2]; [HAF] |
| For Digest, the `uri` field in `Authorization` must be the request-target exactly as sent on the wire (same percent-encoding, same brackets). A client that signed the decoded form while sending the encoded form was refused (403) by firmware that checks. | 1S ([HADH] `digest` comment on the request-target) and RFC 7616 3.4 (the `uri` is the request-target) | [HADH] `digest`; [RFC7616] 3.4 |

INF (from 2.3): send `codes=[All]` with literal brackets and no other reserved characters, so the request-target and the
Digest `uri` are trivially the same string.

### 2.4 Refusal of long code lists

| fact | confidence | citation |
|---|---|---|
| Some firmware serves the stream for `codes=[VideoMotion]` but answers **400** (one camera) or **500** (another) to the same request with nine codes; `codes=[All]` works on both, with filtering done by the client. | 1S | [HADH] README "A device that will not accept a list of event codes"; [HADH] #728 |
| Older reports also show **400** to `codes=[VideoMotion]` on some firmware. | 1S (forum, weak) | [IPCT-1] |
| `404` or `501` to `/cgi-bin/eventManager.cgi` means the device has no CGI event interface at all (some RPC2-only devices). | 1S | [HADH] `client` (`EVENT_CGI_ABSENT`) and README transport table |

---

## 3. Response status and headers

### 3.1 Documented header block

Both Dahua documents give the same success response (status line plus five headers):

| header | value | confidence |
|---|---|---|
| status | `200 OK` ([D326] writes `HTTP/1.1 200 OK`) | 2S ([D140], [D326]: same lineage; also [ADR2] observed `200`) |
| `Cache-Control` | `no-cache` | 2S (same lineage) |
| `Pragma` | `no-cache` | 2S (same lineage) |
| `Expires` | a fixed date far in the future (both documents show the same date in 2099) | 2S (same lineage) |
| `Connection` | `close` | 2S (same lineage) |
| `Content-Type` | `multipart/x-mixed-replace; boundary=<boundary>`; the examples and every observation use `myboundary` | 2S ([D326] + [ADR2]; also [D140], [CUI], [SCR], [ZM]) |

Citations: [D140] 6.10; [D326] 4.9.17; [ADR2].

### 3.2 Facts about the body delimitation

| fact | confidence | citation |
|---|---|---|
| No `Content-Length` and no `Transfer-Encoding` header appears in either documented response; with `Connection: close` the body runs until the camera closes the connection. | INF (from the documented header set and RFC 9112 message-body rules); whether any firmware sends `Transfer-Encoding: chunked` is Q3 | [D140] 6.10; [D326] 4.9.17 |
| The connection stays open with no event for long periods: 330 s with nothing sent was observed. | 1S ([ADR2]); [IPCT-1] describes the same open-ended reply | [ADR2]; [IPCT-1] |
| Some devices answer `200` and then close the connection immediately; a client must treat the end of the body as a failure, not a result. | 1S | [HADH] `client` (`EventStreamClosed`) |

### 3.3 The echoed header quirk

| fact | confidence | citation |
|---|---|---|
| Some firmware writes a copy of an HTTP response header block **inside the body**: a status line (`HTTP/1.1 200 OK`, and one client also accepts `HTTP/1.0 200 OK`) followed by header lines and a blank line, where a boundary is expected. One observation measured 188 bytes. | 2S, independent ([ADR2] wire observation; [SCR] skips a status line of either version found where a boundary is expected, then its headers and any body) | [ADR2]; [SCR] `listenEvents` |
| Related firmware behaviour on other CGI paths: after a complete response with `Connection: close`, a further header line (one firmware: a security header) or a whole second status line (`HTTP/1.1 500 ...`) follows, which strict HTTP parsers reject as data after the end of the message. Reported on a 3.120 firmware for every authenticated CGI response, the event attach included, and earlier on another product line. | 1S ([HADH] #1176, #354) | [HADH] #1176; [HADH] #354; [HADH] `client` (`refusal_is_mangled_framing`) |
| The documented header block (3.1) with `boundary=myboundary` is 183 bytes long; the measured echo was 188 bytes, so the echo is plausibly that block with a few more bytes (another header or a different status line). | INF (byte count computed for this note from 3.1) | [ADR2]; [D326] 4.9.17 |

Consequences (INF, from 3.3 and RFC 2046 section 5.1.1): bytes before the first delimiter are a preamble that RFC 2046
tells a reader to ignore, so an echo **before** the first boundary needs no special handling. An echo **between** parts
(the [SCR] case) appears where a delimiter is expected; a parser that resynchronises by scanning for the next delimiter
line, with the scan bounded, skips it. Where the echo appears on a given firmware is Q2.

---

## 4. Multipart framing

### 4.1 Boundary and delimiter lines

| fact | confidence | citation |
|---|---|---|
| The boundary is taken from the `boundary=` parameter of `Content-Type`. Every documented and observed stream uses `myboundary`. | 2S ([D326] + [CUI]; also [ADR2], [SCR], [ZM]) | [D326] 4.9.17; [CUI] fixtures; [ADR2] |
| A delimiter line is `--` + boundary + CRLF, as in RFC 2046. | 2S ([D326] + [CUI]) | [D326] 4.9.17; [CUI] fixtures; [RFC2046] 5.1.1 |
| Some firmware (one client says Amcrest-branded) writes the delimiter with a space after the dashes: `-- myboundary`. [D140]'s example also shows `-- myboundary ` with spaces on both sides, which may be a typing error in the document. | 1S for the device behaviour ([SCR], which accepts both forms); [D140] is weak support | [SCR] `listenEvents`; [D140] 6.10 |
| The boundary parameter may arrive quoted; one client strips double or single quotes before use. | 1S ([HADH], defensive; no source shows a quoted Dahua boundary) | [HADH] `client` event stream |
| The camera writes a part's delimiter line **before** the part (as the first thing of each part), and writes nothing after the part's body until the next part is ready. So the delimiter that ends a part arrives only with the next part, possibly one heartbeat interval or one event later. | 2S ([ZM] + [HADH]) | [ZM] `NextEvent` comment; [HADH] `client` (waiting for the next boundary "adds up to one heartbeat interval of latency") |
| A close delimiter (`--myboundary--`) is not documented and was not seen in any capture; one client tolerates one. | 1S ([SCR] tolerates it) | [SCR] |

INF (from 4.1): a parser must emit a part as soon as `Content-Length` bytes of body are present, without waiting for the next
delimiter, or every event is delayed until the following part (4.3).

### 4.2 Part headers

| fact | confidence | citation |
|---|---|---|
| Each part carries two headers in this order: `Content-Type: text/plain` and `Content-Length: <decimal>`. | 2S ([D326] + [CUI]; also [D140], [ADR2]) | [D140] 6.10; [D326] 4.9.17; [CUI] fixtures; [ADR2] |
| Header lines end in CRLF. | 2S ([D140] writes `\r\n` explicitly; [CUI] fixtures) | [D140] 6.10; [CUI] |
| A space after the colon is usual but not universal: `Content-Length:9` with no space was seen. | 1S ([HADH] #995) | [HADH] #995 |
| The number of header lines is not fixed: one product's second video channel sends one header line fewer than its first. | 1S ([HADH] `dahua_utils` comment, #587) | [HADH] #587 |

### 4.3 Header/body separator and Content-Length

| fact | confidence | citation |
|---|---|---|
| Normally a blank line (CRLF CRLF) separates the part headers from the body, as RFC 2046 requires. | 2S ([D326] + [CUI]; [PAM] notes the "leading CRLF" before the body) | [D326] 4.9.17; [CUI] fixtures; [PAM] `event_stream` |
| **Quirk: some firmware omits the blank line** and the body starts on the line after `Content-Length`. Seen for heartbeat parts on a 2.640 firmware and for an event part on another product; [D140]'s own example has no blank line either. | 2S ([HADH] #995 + [SCR]) | [HADH] #995; [SCR] `readAmcrestMessage` comment; [D140] 6.10 |
| `Content-Length` counts the body bytes **excluding** the CRLF that precedes the next delimiter (the RFC 2046 delimiter's own leading CRLF). In the public captures every value is exact: a 9-byte `Heartbeat` has length 9, a 41-byte `VideoMotionInfo` line 41, a multi-line JSON body its exact byte count with its interior CRLFs. | 2S ([CUI] captures, recounted for this note; [HADH] "Content-Length excludes the CRLF framing") | [CUI] fixtures; [HADH] `client` |
| `Content-Length` is **not always reliable**: [D140]'s example gives 39 for a 37-byte line (counting the line's CRLF) and 38 for a 37-byte line; [D326]'s example gives 38 for a body of several hundred bytes. One client treats a next delimiter found before the declared end as stronger evidence than the length. Some devices omit `Content-Length` entirely. | 1S for devices ([HADH]: lengths wrong or missing); the documents' errors are weak evidence (examples, not devices) | [HADH] `client` (`_pop_complete_multipart_part` docstring and comments); [D140] 6.10; [D326] 4.9.17 |
| When the blank line is missing and a parser searches past the next delimiter for it, it reads the next part's headers and applies the wrong length: a heartbeat's length 9 truncated the following event to its first 9 bytes. The search for the separator must stop at the next delimiter. | 1S ([HADH] #995) | [HADH] #995 |
| After the body comes CRLF and then the next delimiter. One client also accepts a bare LF there and LF LF as a header separator. | 1S for the CRLF ([CUI]); LF forms are defensive ([HADH]), not observed | [CUI]; [HADH] `client` |

ADR 0012 5.2 already rules that a `Content-Length` that disagrees with the body closes the stream and reconnects. The
quirks above (missing blank line, missing or wrong length) are firmware behaviour that rule will meet; whether Wardenlens
tolerates them is Q4 (a decision for the controller/owner, not a fact).

### 4.4 Line endings and character set

| fact | confidence | citation |
|---|---|---|
| CRLF throughout: delimiter, headers, body lines (including the lines inside a multi-line JSON `data`). | 2S ([CUI] + [D140] explicit `\r\n`) | [CUI]; [D140] 6.10 |
| The body is text; no charset is declared on `text/plain`. JSON `data` may contain user-entered names (rule and region names). | INF (no source states a charset; user names are free text, [HADH] `dahua_utils` mentions a region named with a semicolon) | [HADH] `dahua_utils` |

---

## 5. Event body syntax

### 5.1 Fields

The body is one logical record: `Code=<code>;action=<action>;index=<n>` optionally followed by `;data=<JSON>`.

| field | meaning | confidence | citation |
|---|---|---|---|
| `Code` | event code (section 8). Always first. | 2S ([D326] + [CUI]) | [D326] 4.9.17; [CUI]; [D140] 6.10 |
| `action` | `Start`, `Stop`, `Pulse`, `State`, and others (section 6). | 2S | [D326] 4.9.17; [CUI]; [ADR2] |
| `index` | integer; the channel, **0-based** in responses (request channel 1 = response channel 0). [D326] calls it "meaningless sometimes". A single-channel camera sends `0`. | 2S for 0-based ([D326] 3.5.1 + [HADH] #1176, where the stream reported `index=0` on a one-channel camera) | [D326] 3.5.1, 4.9.17; [HADH] #1176 |
| `data` | optional; a JSON object, present only for some codes. When present it is the **last** field. | 2S ([D326] + [CUI]) | [D326] 4.9.17, 9.1.x; [CUI]; [HADH] `client` docstring quoting the API |

### 5.2 Lexical facts

| fact | confidence | citation |
|---|---|---|
| Fields are separated by `;`, key and value by the first `=`. | 2S ([D326] + [CUI]) | [D326]; [CUI] |
| [D140]'s examples show a space after `Code=` (`Code= AlarmLocal`), and an older description shows spaces after `;` (`Code=eventcode; action=Start; index=0`). No capture shows such spaces. | 1S (documents only; weak) | [D140] 6.10; [HADH] `client` docstring quoting an API text |
| `data` JSON is usually **multi-line** (CRLF inside, three-space indentation in captures), so the record is not one line. | 2S ([CUI] + [D326]) | [CUI]; [D326] 4.9.17, 9.1.6 |
| The JSON may contain `;` and `=` inside strings (a region or rule name chosen by the user). Splitting the whole body on `;` breaks it. | 1S ([HADH] `dahua_utils` comment) | [HADH] `dahua_utils` |
| [D326]'s examples use typographic quotes and `…` placeholders inside JSON; these are document typography, not wire bytes. | INF (devices emit JSON; [CUI] captures use ASCII quotes) | [D326] 4.9.17; [CUI] |

INF (from 5.1 and 5.2): parse `Code`, `action` and `index` as the first three `;`-separated fields, then treat everything after
the literal `;data=` that follows them as the JSON text, to the end of the body. Do not split the JSON on `;`.

---

## 6. Action values

| value | meaning | confidence | citation |
|---|---|---|---|
| `Start` | an edge: the condition began | 2S ([D326] + [CUI]; [ADR2]) | [D326] 4.9.17; [CUI]; [ADR2] |
| `Stop` | an edge: the condition ended | 2S ([CUI] + [ADR2]) | [CUI]; [ADR2] |
| `Pulse` | a momentary event with no Stop (IVS rules, `NewFile`, `MDResult`) | 2S ([D140] + [D326]: same lineage; [IPCM] table) | [D140] 6.10; [D326] 9.1.x; [IPCM] `docs/dahua.md` |
| `State` | a periodic state report: `VideoMotionInfo` arrives with `action=State` repeatedly while motion is active | 2S ([CUI] + [ADR2]; also [SCR]) | [CUI]; [ADR2]; [SCR] event table |
| other words | VTO/doorbell firmware uses further actions (for example `Invite`, `Hangup`) | 1S ([SCR]) | [SCR] event table |
| **case** | [D326]'s own examples write `pulse` and `start` in lower case in some sections, `Start`/`Pulse` in others; [D326] 4.9.17 lists `Start/Stop/pulse`. | 1S (document only) | [D326] 4.9.17, 9.1.x |

INF: compare action words case-insensitively and keep an "other" bucket; the set is open.

---

## 7. The heartbeat part

### 7.1 Form

| fact | confidence | citation |
|---|---|---|
| A heartbeat is an ordinary part (`Content-Type: text/plain`, `Content-Length: 9`) whose body is the 9 bytes `Heartbeat`, with no `Code=`. | 2S ([D326] + [CUI]; also [ZM], [HADH]) | [D326] 4.9.17 example; [CUI]; [ZM]; [HADH] |
| On some firmware the heartbeat part lacks the blank line after its headers (4.3). | 1S ([HADH] #995) | [HADH] #995 |
| A heartbeat carries no event; clients drop it but count it as proof that the connection is alive. | 2S ([HADH] + [ZM]) | [HADH] `client`; [ZM] |

### 7.2 Whether it is sent

| fact | confidence | citation |
|---|---|---|
| With `heartbeat=5`, cameras send a heartbeat part about every 5 s; two clients rely on this and use a read timeout that is a multiple of it (one uses 60 s). | 2S ([HADH] + [ZM]; [CUI] captures show heartbeat parts interleaved with events) | [HADH] `client` (`EVENT_STREAM_HEARTBEAT_SECONDS`, `EVENT_STREAM_READ_TIMEOUT_SECONDS`); [ZM]; [CUI] |
| **On at least one firmware the `heartbeat=` parameter produced no heartbeat parts within 25 s.** | 1S ([ADR2], wire observation) | [ADR2]; ADR 0002 risk 3 |
| [D326] says the device sends heartbeats when the parameter is present; it does not say what happens without it. | 1S | [D326] 4.9.17 |

INF: heartbeat support is firmware-dependent. ADR 0012 5.2 already does not rely on it (TCP keepalive plus a 60 s
`magicBox.cgi?action=getSystemInfo` probe). Requesting `heartbeat=` is harmless where it is ignored (Q5: is it?), and where
honoured each heartbeat is a 9-byte body that the parser must accept and drop.

---

## 8. Event codes and their `data`

### 8.1 Codes relevant to Wardenlens

| code | actions seen | `data` | confidence | citation |
|---|---|---|---|---|
| `VideoMotion` | Start, Stop | often present: `Id` (array of ints, the motion window ids), `RegionName` (array of strings), `SmartMotionEnable` (bool); some firmware sends only `SmartMotionEnable`; [D140]/[ADR2]-era firmware sends no `data`. | 2S ([CUI] + [HADH] README; [ADR2] for the form without data) | [CUI]; [HADH] README events example; [ADR2]; [D140] 6.10 |
| `VideoMotionInfo` | State (repeated while motion lasts) | none seen | 2S ([CUI] + [ADR2]; [SCR]) | [CUI]; [ADR2]; [SCR] |
| `SmartMotionHuman`, `SmartMotionVehicle` | Start, Stop | `RegionName`, `WindowId`, `object` (array of objects, each with a `Rect` of four ints and, for vehicles, a `VehicleID`) | 1S for the payload ([CUI] vehicle capture); 2S for the codes ([D326] 4.9.17 + [PAM]) | [CUI]; [D326] 4.9.17; [PAM] `event.py` |
| `CrossLineDetection` | Start/Stop on some firmware, Pulse in [D326] | `Object` with `BoundingBox` (four ints, coordinates scaled to 0..8192) and on newer firmware `ObjectType` (`Human`, `Vehicle`, ...); `DetectLine` (array of points); `Direction` (`LeftToRight`, `RightToLeft`, `Any`) | 2S for `Object.ObjectType` ([HADH] README + [SCR]); 1S for the rest ([D326] 9.1.6) | [D326] 9.1.6; [HADH] README "Smart Motion is derived from the IVS event"; [SCR] |
| `CrossRegionDetection` | as above | `Object`/`Objects`, `DetectRegion`, `Action` (`Appear`, `Disappear`, `Cross`, `Inside`), `Direction` (`Enter`, `Leave`, `Both`) | 1S ([D326] 9.1.7) | [D326] 9.1.7 |
| `RtspSessionDisconnect` | Start, Stop ([ADR2]); Start ([IPCM]) | none seen | 2S, independent ([ADR2] + [IPCM]) | [ADR2]; [IPCM] `docs/dahua.md`; listed as unhandled in [CUI] |
| `NewFile` | Pulse | file details (not needed) | 1S ([IPCM]) | [IPCM] |

[ADR2] observed this meaning of `RtspSessionDisconnect`: it fires when another client's RTSP session ends. [IPCM] describes
it the same way ("when a RTSP client disconnects").

### 8.2 Other documented codes (recognise, count as Other)

From [D326] 4.9.17 (list) and [HADH] `const` (subscription list); 2S for presence of the names (document plus client):
`VideoLoss`, `VideoBlind`, `AlarmLocal`, `AlarmOutput`, `StorageNotExist`, `StorageFailure`, `StorageLowSpace`,
`AudioMutation`, `AudioAnomaly`, `LeftDetection`, `TakenAwayDetection`, `VideoAbnormalDetection`, `FaceDetection`,
`VideoUnFocus`, `WanderDetection`, `RioterDetection`, `ParkingDetection`, `MoveDetection`, `HeatImagingTemper`,
`CrowdDetection`, `FireWarning`, `FireWarningInfo`, `ObjectPlacementDetection`, `ObjectRemovalDetection`, `MDResult`,
`NTPAdjustTime`, `TimeChange`, `IntelliFrame`, `InterVideoAccess`, `LoginFailure` (config name `LoginFailureAlarm`),
`SystemState` ([IPCM]), `StorageChange` ([CUI]). The set is open: every source lists codes the others do not.

`MDResult` carries a motion grid (18 rows by 22 columns, one mask per row) in `data` as comma-separated numbers, not JSON
([D140] 6.10, 1S).

---

## 9. Part sizes

| part | body bytes | confidence | citation |
|---|---|---|---|
| heartbeat | 9 | 2S | [D326]; [CUI] |
| `VideoMotionInfo` State | 41 | 1S ([CUI], recounted) | [CUI] |
| `VideoMotion` Start/Stop without data | 37 / 36 | 2S ([D140] example text + [ADR2]) | computed for this note from the syntax |
| `VideoMotion` with the three-key `data` | about 130 | 1S ([CUI]) | [CUI] |
| `SmartMotionVehicle` with one object | about 220 | 1S ([CUI]) | [CUI] |
| a whole part including headers | about 190 bytes observed | 1S ([ADR2] via ADR 0012 5.2) | ADR 0012 5.2; [ADR2] |
| IVS and traffic (ANPR) parts | "large" JSON; one client buffers across TCP chunks specifically for ANPR payloads; no size is given | 1S, no number | [HADH] `client` comment |

ADR 0012 5.2 caps a part body at 8 KiB and a header block at 8 KiB with 32 headers. Every size measured above is far below
these. Whether IVS parts with many objects or traffic parts exceed 8 KiB is Q6.

---

## 10. Authentication (for #318)

### 10.1 Scheme and challenge

| fact | confidence | citation |
|---|---|---|
| A request without `Authorization` gets `401` with a `WWW-Authenticate` challenge; the client repeats the request with `Authorization: Digest ...`. | 2S ([D140] + [D326], same lineage; [HADH], [PAM], [ZM] all use Digest) | [D140] 3.2; [D326] 3.4 |
| [D326] names RFC 7616 as the Digest specification. | 1S | [D326] 2 (References), 3.4 |
| The challenge seen in documents and reports carries `realm`, `nonce`, `qop="auth"` and (newer) `opaque`; **no `algorithm` parameter**, so MD5 applies (RFC 7616 3.3: absent algorithm means MD5). | 2S ([D326] example + a reported real challenge in [HADH] #947) | [D326] 3.4; [HADH] #947 comments; [RFC7616] 3.3 |
| [D140]'s example challenge carries `stale=FALSE` (upper case) and no `opaque`. | 1S (document) | [D140] 3.2 |
| Realm conventions vary by generation: `DH_<MAC hex>` ([D140]), `Device_<MAC hex>` ([D326]), `Login to <hex id>` (reported real challenge). One client's tests also use `Login to device, channel 1` (a comma inside the quoted realm) as a form devices send. | 1S each | [D140] 3.2; [D326] 3.4; [HADH] #947; [HADH] `digest` (`split_header_fields`) |
| Nonces are opaque strings of varying form (a hex-like string with a letter in it in [D140], a decimal string in a reported real challenge). | 1S | [D140] 3.2; [HADH] #947 |
| `qop="auth,auth-int"` (both offered) is mentioned as something devices send. | 1S ([HADH] `digest` comment) | [HADH] `digest` |
| No public source shows a Dahua challenge with `algorithm=SHA-256` (or `-sess`, or `userhash`). The `SHA-256` case in [HADH] #947 was a test case of the client, not a device observation. | absence, see Q7 | [HADH] #947 |
| The response is computed per RFC 7616 from username, realm, password, method, request-target `uri`, `nonce`, `nc`, `cnonce`, `qop`; `opaque` is echoed back. | 2S ([D326] 3.4 + [RFC7616]) | [D326] 3.4; [RFC7616] 3.4.1 to 3.4.3 |

Synthetic check vector: use RFC 7616 section 3.9.1's published MD5 and SHA-256 examples, not any camera value.

### 10.2 Failure codes

| fact | confidence | citation |
|---|---|---|
| An expired nonce, or no Authorization, gives `401` with a new challenge. | 1S ([D326] 3.4) | [D326] 3.4 |
| **[D326] says a wrong digest gives `403 Forbidden`** (empty body), not 401. | 1S (document) | [D326] 3.4 |
| In practice clients see `401` for a wrong password: one client treats a `401` whose challenge repeats the nonce it just answered (and is not marked stale) as a refusal, after one retry; it treats `403` as "credentials accepted, this account may not use this endpoint". | 1S ([HADH]) | [HADH] `digest` `request`; [HADH] `client` (`_is_login_refused`) |
| A device that cannot be satisfied by any password (unknown scheme) also answers 401; that is not a refusal of the password. | 1S | [HADH] `digest` (`ANSWERABLE_SCHEMES`) |

The 401-or-403 question matters for ADR 0012 5.2's refusal rule; see Q8.

### 10.3 Nonce reuse, nc and stale

| fact | confidence | citation |
|---|---|---|
| Some devices accept a cached challenge (preemptive Authorization with the same nonce and an incremented `nc`); others refuse it every time and reissue **the same nonce**, so each request costs a 401 then a 200. Two device families showed the second behaviour. | 1S ([HADH]) | [HADH] `digest` `cached_authorization` |
| Some devices refuse a reused `nc`. | 1S ([HADH], stated as a reason for its counter handling) | [HADH] `digest` `request` docstring |
| Whether any Dahua firmware sends `stale=true` is not shown by any source; [D140] shows `stale=FALSE`. | absence, Q9 | [D140] 3.2 |
| Nonce lifetime is not documented. | absence, Q9 | none |

INF (from 10.3): for the event stream the question is minor (one authenticated request per connection). For the 60 s
liveness probe of ADR 0012 5.2, plan for a fresh 401 challenge on every probe; under ADR 0012's rule that challenge-less
first requests and challenges do not count, this costs a round trip, not a budget slot.

### 10.4 Basic authentication

| fact | confidence | citation |
|---|---|---|
| [D140] (2014) says the product supports Basic and Digest. | 1S (document) | [D140] 3.2 |
| [D326] (2023) mentions only Digest. | 1S (document) | [D326] 3.4 |
| Old firmware (2014 and 2015 builds) answers with a **Basic** challenge (`realm="Device_CGI"` in one report) and never offers Digest on CGI. | 1S ([HADH]) | [HADH] `digest` comment; [HADH] #583 |
| One client tries Basic first and falls back to Digest; modern firmware works with Digest. | 1S ([PAM]) | [PAM] `http.py` |

ADR 0012 5.2: Basic is never answered. Consequence (INF): firmware that offers only Basic is unsupported and must surface as
an unsupported-authentication error, not as a refused credential (it is not a failed authentication).

### 10.5 Lockout

| fact | confidence | citation |
|---|---|---|
| The `General` config has `LockLoginEnable`, `LockLoginTimes`, `LoginFailLockTime` (seconds) and `CheckDuration`, with a `LocalPolicy` copy; the example values are enabled, 3 attempts, 1800 s, 30. | 1S ([D326] 4.6.1) | [D326] 4.6.1 |
| Devices lock **the source IP** after repeated failed logins; reports give about 30 minutes, and one recorder's own policy as 5 failures then 300 s. Newer web interfaces expose this as "Account Lockout" with a configurable attempt count and lock time. | 2S ([HADH] README + [LC] for "about 30 minutes") | [HADH] README warnings; [LC] |
| Because the lock is per source address, failed attempts from any protocol (ONVIF, CGI) on the same host lock out all of them. | 1S ([HADH] README) | [HADH] README ONVIF note |
| A separate refusal, "Exceeded maximum number of connections", needs a reboot, not a wait. | 1S ([HADH] README) | [HADH] README |
| A `LoginFailure` event exists and can itself be subscribed to. | 1S ([D326] 4.9.10 `LoginFailureAlarm`; [D140] 6.6) | [D326] 4.9.10; [D140] 6.6 |

This supports ADR 0012 5.2's budget of one failed authentication per credential fingerprint.

---

## 11. Connection behaviour

| fact | confidence | citation |
|---|---|---|
| The attach response is held open indefinitely by the camera; the client recycles it. No source documents a camera-side maximum lifetime. | 2S ([ADR2] 330 s and a 25 min watch + [HADH] "held open for as long as the entry is loaded") | [ADR2]; [HADH] README transport table |
| Clients do not set a total timeout on the stream; one uses a 60 s read timeout with `heartbeat=5`; another sets no read timeout and relies on TCP keepalive (20 s idle, 10 s interval, 5 probes). | 2S ([HADH] + [PAM]) | [HADH] `client`; [PAM] `event.py`, `config.py` |
| One client's general HTTP total timeout of 5 minutes, applied to the stream by mistake, tore down a healthy stream every 5 minutes. | 1S | [HADH] `client` comment |
| Clients reconnect with a backoff (one: up to 10 minutes for a stream that stays silent). | 1S | [HADH] README; [HADH] `client` comment |
| A camera reboot: no source describes what the stream sees (FIN, RST, or silence). | absence, Q10 | none |
| A frequent extra poll on one camera was followed by logins failing a day or two later; that client warns against polling too often. | 1S (single report) | [HADH] README "Poll ordinary motion state", #1182 |
| `eventManager.cgi?action=getCaps` exists in the documents but answered "Invalid Request" on one firmware; `magicBox.cgi?action=getSystemInfo` worked. | 1S ([ADR2]); [D326] 4.9.18 and 4.6.12 document both | [ADR2]; [D326] |

### 11.1 Firmware differences (generic `major.minor`)

| firmware | difference | confidence | citation |
|---|---|---|---|
| 2.2xx to 2.4xx (2012 to 2015 builds) | Basic-only CGI on some; `data` field absent from `VideoMotion`. | 1S each | [HADH] #583; [D140] |
| 2.640 (2018 build) | heartbeat parts without the blank line. | 1S | [HADH] #995 |
| 2.8xx | normal framing (a camera on 2.880 worked where 3.120 failed). | 1S | [HADH] #1176 |
| 3.120 (2026 build) | stray header data after `Connection: close` on every authenticated CGI response. | 1S | [HADH] #1176 |
| one current-generation firmware (ADR 0002) | `heartbeat=` not honoured; echoed header in the event body. | 1S | [ADR2] |

---

## 12. Test-vector guidance

Every vector is synthetic, built from the facts above; none is copied from a source capture. Name the note section in a
comment on each test.

1. **Baseline stream (4.1, 4.2, 4.3, 5.1).** Delimiter `--myboundary` CRLF, `Content-Type: text/plain` CRLF,
   `Content-Length: N` CRLF, CRLF, body of N bytes, CRLF, next delimiter. Use the sizes computed for this note:
   `Code=VideoMotion;action=Start;index=0` (37), `Code=VideoMotion;action=Stop;index=0` (36),
   `Code=VideoMotionInfo;action=State;index=0` (41), `Code=RtspSessionDisconnect;action=Start;index=0` (47),
   `Code=RtspSessionDisconnect;action=Stop;index=0` (46), `Heartbeat` (9).
2. **Multi-line data (5.2, 8.1).** A `VideoMotion` Start with `data={` CRLF, lines with three-space indent,
   `"Id" : [ 0 ],` / `"RegionName" : [ "Lawn" ],` / `"SmartMotionEnable" : false`, CRLF, `}`; with that synthetic
   region name the body is 128 bytes. Include a variant whose JSON string contains `;` and `=` (for example a
   `CrossLineDetection` Pulse with a rule name `"Gate; north"`); compute its length in the test, do not hard-code it.
3. **Echoed header (3.3).** (a) the 183-byte documented header block (3.1) as a preamble before the first delimiter;
   (b) the same block between two parts, where a delimiter is expected. Assert the events on both sides are unchanged.
4. **Missing blank line (4.3).** A heartbeat part with no CRLF CRLF, followed by an event part; assert the event is not
   truncated to 9 bytes (the 4.3 failure) and whatever the parser does is bounded by the next delimiter.
5. **Wrong and missing Content-Length (4.3).** A length larger than the body with the next delimiter inside the claimed
   range; a length smaller than the body; no `Content-Length` header; a non-numeric value; a value beyond the cap. The
   expected outcome (typed error and reconnect, per ADR 0012 5.2) is the ticket's, not this note's.
6. **Delimiter variants (4.1).** `-- myboundary`; a quoted `boundary="myboundary"` in Content-Type; a boundary of 70 and of
   71 bytes (RFC 2046 limit); `Content-Length:9` with no space.
7. **Latency (4.1).** Feed one complete part and no following delimiter: the event must be emitted at once.
8. **Splits (all).** Every byte split of each stream above, including inside the delimiter and inside `\r\n`.
9. **Action and index (5.1, 6).** Lower-case `start`/`pulse`; an unknown action; `index=1`; a non-numeric index; an
   unknown code (counted Other).
10. **Digest (10.1 to 10.3).** Use RFC 7616 3.9.1's published example vectors for MD5 and SHA-256. For challenge
   parsing use synthetic challenges in the three realm styles of 10.1 with made-up MAC-like ids and nonces: with and
   without `opaque`, `stale=FALSE`, `qop="auth,auth-int"`, a comma inside the quoted realm, a Basic challenge.

---

## 13. Open questions

- **Q1 SHA-256 on Dahua.** No source shows a Dahua challenge offering `algorithm=SHA-256`. ADR 0012 5.2 prefers SHA-256
  when offered; whether any firmware offers it (and whether it offers both MD5 and SHA-256 in two headers) is unknown.
  Settled by a challenge observed on an owner camera (owner ruling needed for a capture) or a newer public API document.
- **Q2 Where the echoed header appears** (3.3): before the first delimiter only, or between parts too, and whether it
  repeats. ADR 0002's observation does not say; [SCR] handles the between-parts case. Settled by a wire observation.
- **Q3 Transfer-Encoding.** Does any firmware send the attach response chunked (with `Transfer-Encoding: chunked`) rather
  than close-delimited? Not documented, not reported. Settled by observation; until then the parser should be fed the
  de-chunked body by the HTTP layer either way (INF).
- **Q4 Tolerance policy** (4.3): ADR 0012 5.2 closes the stream on a Content-Length that disagrees with the body; public
  sources show firmware with missing blank lines and missing or wrong lengths. Whether Wardenlens should tolerate any of
  these (bounded by the next delimiter) or reject them is a design decision for the controller and owner.
- **Q5 Unknown parameters.** Does firmware that ignores `heartbeat=` accept the parameter silently, or can it refuse the
  request (as long code lists are refused, 2.4)? Only one observation, which accepted it.
- **Q6 Large parts** (9): the size of IVS parts with many objects and of traffic/ANPR parts against the 8 KiB cap. No
  number in any source.
- **Q7 `-sess`, `userhash`, `auth-int` only.** Never shown by any source for Dahua; ADR 0012 refuses them.
- **Q8 Refusal status** (10.2): [D326] says 403 for a wrong digest, field reports say 401. Which firmware sends which,
  and whether a 403 on the attach path can mean "this user lacks the event permission". Affects how ADR 0012's refusal
  rule classifies a 403.
- **Q9 Nonce lifetime and `stale`** (10.3): how long a nonce lives, whether `stale=true` is ever sent, and whether a
  reused nonce with incremented `nc` is accepted, vary or are undocumented.
- **Q10 Reboot and network loss** (11): what the client sees when the camera reboots (FIN, RST, silence) and how soon the
  attach is accepted again after boot.
- **Q11 Lockout parameters** (10.5): the default attempt count and lock time per firmware generation, and whether the
  lock is per source IP, per account, or both. Sources disagree (3/1800 s example, 5/300 s on a recorder, "about 30
  minutes").
- **Q12 HTTP version.** The documents show `HTTP/1.1`; [SCR] also accepts an echoed `HTTP/1.0 200 OK`. Whether some
  firmware answers the attach in HTTP/1.0 is unknown.
- **Q13 Codes list form.** Whether spaces after commas inside `codes=[...]` (as in [D326]'s table) are accepted.

---

## 14. Sources

All read between 2026-12-20 and 2026-12-21. No code was copied from any of them; facts only, under the owner ruling of
section 0. Raw copies used for reading were kept outside the repository and not executed.

| key | source | licence | how used |
|---|---|---|---|
| [D140] | "DAHUA HTTP API FOR IPC", Version 1.40 (document history to 2014-05-12), sections 3.2 Authentication and 6.10 Attach; mirror at https://data.nag.wiki/Dahua/IP_camera/DAHUA_HTTP_API_FOR_IPC%26SD-V1.40.pdf | vendor document, no licence stated | request syntax, documented response, example part layout, Basic and Digest description |
| [D326] | "API of HTTP Protocol Specification", V3.26, 2023-02-28 (vendor name not printed; same document family as [D140]); copy at https://cdn.shopify.com/s/files/1/0747/5383/5293/files/HTTP_API_3.26.pdf; sections 2, 3.4, 3.5.1, 4.6.1, 4.6.12, 4.9.10, 4.9.17, 4.9.18, 9.1.6, 9.1.7 | vendor document, no licence stated | parameters (`heartbeat`, `keepalive`), response example, heartbeat part, Digest (RFC 7616, 401/403), lockout config (4.6.1), `LoginFailureAlarm` (4.9.10), `getSystemInfo` (4.6.12), IVS `data` |
| [RFC7616] | RFC 7616, HTTP Digest Access Authentication, https://www.rfc-editor.org/rfc/rfc7616 ; sections 3.3, 3.4, 3.9.1 | IETF Trust | Digest rules and test vectors |
| [RFC2046] | RFC 2046, MIME Part Two, section 5.1.1, https://www.rfc-editor.org/rfc/rfc2046 | IETF Trust | delimiter and preamble rules, 70-byte boundary limit |
| [HADH] | Home Assistant custom integration `rroller/dahua`, https://github.com/rroller/dahua : files `custom_components/dahua/client.py`, `digest.py`, `dahua_utils.py`, `const.py`, `README.md`; issues #354, #583, #587, #728, #947, #995, #1176, #1182 | MIT | multipart quirks, heartbeat use, timeouts, Digest behaviour, Basic on old firmware, lockout reports, firmware differences (comments and issue text, read as facts) |
| [PAM] | `tchellomello/python-amcrest`, https://github.com/tchellomello/python-amcrest : `src/amcrest/event.py`, `http.py`, `config.py` | GPL-2.0 | attach URL, part body read after Content-Length, Basic-then-Digest, TCP keepalive values |
| [SCR] | Scrypted Amcrest plugin, https://github.com/koush/scrypted : `plugins/amcrest/src/amcrest-api.ts` | Apache (plugin `package.json`) | echoed status line in the stream, `-- myboundary` variant, missing blank line, event/action table |
| [ZM] | ZoneMinder, https://github.com/ZoneMinder/zoneminder : `src/zm_monitor_amcrest.cpp`, `src/zm_amcrest_parse.h` | GPL-2.0-or-later | `heartbeat=5` with `[All]`, delimiter arrives only with the next part, heartbeat as message |
| [CUI] | `calebcall/camera-ui-amcrest`, https://github.com/calebcall/camera-ui-amcrest : `src/fixtures/event-stream-capture.txt`, `event-stream-smartmotion.txt`, `src/amcrest/unhandled-codes.ts` | MIT | framing, exact Content-Length semantics (recounted), `data` payload shapes, sizes; no bytes reproduced here |
| [IPCM] | `ItsNotGoodName/ipcmanview`, https://github.com/ItsNotGoodName/ipcmanview : `docs/dahua.md` | MIT | `RtspSessionDisconnect`, `NewFile`, `SystemState` meanings |
| [ADR2] | Wardenlens ADR 0002 section 3 and open risk 3 (S1 spike wire observation, owner capture summarised in the ADR) | project | 200 + `myboundary`, parts and codes seen, heartbeat not honoured, echoed header 188 bytes, 330 s idle, `curl -g` |
| [LC] | learncctv, "Dahua Account Has Been Locked", https://learncctv.com/dahua-account-has-been-locked/ | blog, no licence | lock duration about 30 minutes |
| [HAF] | Home Assistant community, "Help with HTTP command with square brackets", https://community.home-assistant.io/t/help-with-http-command-with-square-brackets/746931 (search-result summary only) | forum | curl `-g` for brackets; weak |
| [IPCT-1] | IP Cam Talk threads on the Dahua HTTP API attach endpoint, for example https://ipcamtalk.com/threads/dahua-http-api-ivs-subscribe-to-events.80339/ (page refused automated fetch; search-result excerpts only) | forum | open-ended reply, 400 on a code list; weak |

Also consulted and not relied on: openHAB `ipcamera` binding (EPL-2.0), which uses `codes=[All]` like the others.
