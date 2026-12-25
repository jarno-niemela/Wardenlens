# wardenlens-dahua
Protocol note: docs/protocols/dahua-cgi.md   Tickets: #282 (parser), #318 (session), #784 (`serve`)

What this crate implements: the pure, incremental parser of the `eventManager.cgi?action=attach` response body
(`Boundary`, `Parser`, `Event`), and `DahuaSource`, the motion event source of one camera channel over an injected connector,
credential source and clocks (core's `SignalSource`). It opens no socket itself. `wardenlens serve`
runs one session per camera whose catalogue entry lists CGI events (#784, "In `serve`" below).
Every wire fact below cites the note (`note N.N` = a section of `docs/protocols/dahua-cgi.md`); a fact the note lacks is
not used. ADR 0012 5.2 is the contract, as amended by #282 (tolerance) and #318 (session).

## Supported
- Catalogue terms (`cameras/FORMAT.md`): Dahua `IPC-HFW4431R-Z` (`cameras/dahua/ipc-hfw4431r-z.toml`, `support = partial`):
  `dahua_cgi` events `motion` and `client_disconnect` observed (ADR 0002 section 3). The catalogue lists no firmware family
  for it, so none is claimed here.
- Other models and firmware: framing variants seen on other firmware families (note 11.1) are tolerated as below, but are
  not confirmed on a model of ours; nothing is claimed for them.

## Messages used
| message | what the parser does | note |
|---|---|---|
| `GET /cgi-bin/eventManager.cgi?action=attach&codes=[All]` HTTP/1.1, headers `host` and, after a challenge, `authorization` | the only request sent. The brackets are raw, so the request target is also the Digest `uri`. No `heartbeat=` or `keepalive=` | note 2.1, 2.2, 2.3, 7.2 |
| `401` with `WWW-Authenticate` | see "Authentication" | note 10.1, 10.4 |
| `200` | the event stream; a chunked body is de-chunked by hyper (note Q3) | note 3.1, 3.2 |
| any other status | a failure; no redirect is followed | note 2.4, 10.2 |
| `Content-Type: multipart/x-mixed-replace; boundary=<b>` | `Boundary::from_content_type` reads `<b>` (a quoted value too); at most 70 bytes of RFC 2046 `bchars` | note 3.1, 4.1 |
| delimiter line `--<b>`, `-- <b>`, closing `--<b>--` / `-- <b>--` | a part starts at a delimiter that begins a line; the closing form ends the stream | note 4.1 |
| part headers `Content-Type: text/plain`, `Content-Length: <n>` | `Content-Type` must be `text/plain` (parameters ignored); `Content-Length` optional, decimal, no space needed after the colon; names are case-insensitive; other headers ignored | note 4.2 |
| the body line `Code=<code>;action=<action>;index=<n>` | the first three `;` fields, read from the first non-empty line; the `data=` JSON is never read or split | note 5.1, 5.2 |
| actions `Start`, `Stop`, `State`, `Pulse` | compared case-insensitively; anything else is `Action::Other` and counted | note 6 |
| codes `VideoMotion`, `VideoMotionInfo`, `RtspSessionDisconnect` | typed; every other code is `Code::Other` and counted, never reflected. The source yields only `VideoMotion` `Start` and `Stop` (see "Motion") | note 8.1, 8.2 |
| heartbeat part (`Heartbeat`, 9 bytes) | has no `Code=`, so it is a counted malformed part; its bytes restart the idle time like any others | note 7.1 |

Where the parser accepts each framing quirk (the tolerance, below) is the main behaviour of this crate.

### Authentication
- The first request of every attempt carries no credential. A 200 to it is accepted as it is.
- **Choice of challenge:** Digest with SHA-256, else Digest with MD5 (also when `algorithm` is absent, note 10.1; the answer then names
  none either). Needed: `realm`, a non-empty `nonce`, a `qop` list with `auth`. Refused as `ChallengeError::Unsupported`: no `qop`, `auth-int`
  only, `-sess`, another `algorithm`, `userhash=true`, a repeated or unreadable parameter, another scheme.
- **Answer:** `username`, `realm`, `nonce`, `uri`, `algorithm` if given, `qop=auth`, `nc`, `cnonce` (16 random bytes in hex), `response`,
  `opaque` if given (note 10.1). `nc` counts how often this source answered the same nonce in a row, because some cameras issue a nonce
  again and refuse a repeated count (note 10.3). An answer that was never sent (no second connection) is not counted. Residual: a new
  source starts at `nc=1`, so a camera that both issues its nonces again and refuses a repeated count would answer it with 401, which
  ends the source although the password is right (#784).
- **Connection:** the answer goes out on the connection of the challenge when the camera keeps it open, else on a new one. If the second
  request of a connection gets no response that can be read (a close, a broken connection, a timeout, a malformed head), the source uses a
  new connection for every later answer.
- **`stale=true`** (note 10.3, Q9) with a new nonce is answered once per attempt, if the login limit has room for it (see "Unconfirmed
  logins"); if not, the attempt fails as `StaleNonce`, which is no refusal.
- **Basic** (note 10.4) only for a camera whose opt-in is on (`Target::with_allow_basic_auth`, default off, ADR 0002 item 15) and that offers no
  Digest at all. A header that is malformed or cannot be read to its end may hide a Digest, so it is never answered with Basic
  (`ChallengeError::Unsupported`). Without the opt-in the error is `ChallengeError::BasicNotAllowed` and no credential is sent.

### Tolerance (controller ruling #282 on note Q4, amends ADR 0012 5.2)
| form | accepted how | note |
|---|---|---|
| no blank line after the headers | the header block ends at the first line that is not `Name: value` (a token name, a colon); that line is the first body line. The test is made at the first byte that cannot belong to a header name, so a body that starts `Code=` is recognised at once; a token-only line (a heartbeat) at its line end. A line that begins `-` is judged only at its line end, because it may be a delimiter | note 4.3 |
| headers run into the next delimiter | the end-of-headers search never crosses a delimiter line: the part has no body, is counted malformed, and the next part is whole (the truncation of an event to a heartbeat's length cannot happen) | note 4.3 |
| `Content-Length` missing | allowed; the part ends at the next delimiter, so its event is emitted with that delimiter, not before | note 4.3 |
| `Content-Length` longer than the body | the delimiter wins: the body is what precedes the delimiter's line end; counted in `Stats::length_mismatches` | note 4.3 |
| `Content-Length` counts the line end | not an early emit (the byte after the counted bytes is not a line end); the delimiter ends the part, the line end is not body; counted | note 4.3 |
| `Content-Length` shorter than the body | see "Early emit" below: the delimiter-delimited body is used; counted, never fatal | note 4.3 |
| non-numeric `Content-Length`, or a duplicate | still an error (`InvalidContentLength`, `DuplicateHeader`) | note 4.3 |
| delimiter `-- <b>` | the one recorded variant: `--`, one space, the boundary. Two spaces, a tab or a leading space are text, not delimiters. The same rule decides in the preamble, where a header is expected and in a body: `--<b>X`, `--<b>--X`, `--<b> ` (a trailing space, the form [D140] shows and note 4.1 says "may be a typing error", 1S weak) and `-- <b>X` start with the boundary and go on, so they are `MalformedDelimiter` everywhere. The closing form `--<b>--` needs its line end too | note 4.1 |
| LF-only line ends | accepted for delimiter, headers, blank line and the line end before a delimiter | note 4.4, 4.3 |
| `Content-Length:9` | accepted (spaces and tabs around the value are trimmed) | note 4.2 |
| echoed response header (the `HTTP/1.1 200 OK` block) | **before the first part**: skipped as preamble (RFC 2046), at most 8 KiB, nothing buffered. **Between parts** (note Q2 is open): accepted too, because the delimiter is authoritative: the block becomes trailing bytes of the part before it, counted in `length_mismatches`, bounded by the 8 KiB part cap. It is never parsed | note 3.3, Q2 |

### Early emit
The camera writes a part's delimiter before the part and nothing after its body until the next part is ready (note 4.1), so
waiting for the next delimiter would hold every event back by one event or heartbeat interval, and on firmware that does not
honour `heartbeat=` (note 7.2) for minutes. A part with a `Content-Length` is therefore emitted before its delimiter, but only
when the `Content-Length` bytes have arrived **and the byte right after them is a line end** (CRLF or LF; a lone CR at the end
of the input so far waits for one more byte). This relies on the camera sending the body's line end with the body (note 4.3,
"after the body comes CRLF"; whether it is sent together with the body is not recorded: see the open questions below).
- Length correct, line end follows: emitted at once; a heartbeat with no blank line (note 4.3, 7.1) is counted at its line end
  (`Content-Length: 9`, `Heartbeat`, CRLF or LF), without waiting for the next delimiter.
- The byte after the counted bytes is anything else: the length is wrong (note 4.3: lengths are wrong on some devices). No early
  emit; the part ends at the next delimiter, its delimiter-delimited body is used, and `Stats::length_mismatches` counts it. So
  `index=12` with a length of 37 gives `index = Some(12)`, `index=0x` with 37 stays a counted malformed part, `index=3` with 29
  keeps its index. A short length cannot cut an event into a different valid one, unless the cut falls on a line end (next point).
- Residual: a length that ends exactly at a line end inside a longer, multi-line body (for example the first line of a JSON `data`)
  emits at that line end and skips the rest, counted. The event line is the first line, so the event is the same either way.
- Residual: until the line end arrives nothing is emitted, so a camera that sends the body without its line end until the next part
  is as late as with no early emit (the delimiter then ends the part).
The decision depends only on the bytes, never on how they were split.

## Limits
SEC-2 and SEC-3: every length is checked before it is waited for or buffered; counters use checked or saturating arithmetic.
| limit | value | error when exceeded |
|---|---|---|
| boundary | 70 bytes, `bchars` only (RFC 2046) | `BoundaryError` / `ContentTypeError` before a parser exists |
| bytes before the first delimiter | 8 KiB (`MAX_PREAMBLE_BYTES`) | `PreambleTooLong`; nothing buffered |
| header block of a part | 8 KiB, 32 headers (`MAX_HEADER_BLOCK_BYTES`, `MAX_HEADERS`) | `HeaderBlockTooLarge`, `TooManyHeaders` |
| `Content-Length` claim | at most 8 KiB, refused at once, without waiting for the body | `PartTooLarge` (any digit string; saturates at `u64::MAX`) |
| part body, from the end of the headers to the line end before the next delimiter, whatever `Content-Length` says | 8 KiB (`MAX_PART_BODY_BYTES`) | `MissingBoundary` ("no delimiter within the limit of a part body") |
| buffer | one `Vec`, allocated once, `MAX_BUFFERED_BYTES` (body cap + 2 for a CRLF; never grows) | not reachable |
| parts per second | 256 in a one-second window (`MAX_PARTS_PER_SECOND`, ADR 0012 5.2); heartbeats count | `TooManyParts`: the connection ends, because a part that is not processed may be a stop |
| response head | 8 KiB (`MAX_HEAD_BYTES`, also hyper's read buffer) and 64 headers (`MAX_HEAD_HEADERS`; our choice) | `BadResponse` (hyper does not say whether the head was too large or invalid) |
| `WWW-Authenticate` | 1 KiB per header field (`MAX_CHALLENGE_BYTES`, ADR 0012 5.2) | `ChallengeError::TooLong` |
| body of a 401 | 8 KiB and 1 s; past that a new connection is used | none |
| queued items | the signals of one read (at most 8 KiB of stream) and one `Lost`; the source reads only when it has nothing to yield | none |
The 8 KiB figures are far above every measured part (about 190 bytes, note 9); whether IVS or traffic parts reach them is
note Q6. A failed delimiter candidate (a line that begins like the delimiter) counts against the part cap.
After any framing error the parser is finished: it returns the same error for every later call and holds no buffered bytes.

## Failure and reconnect
Parser level (this crate): a framing `Error` means close the connection and reconnect (ADR 0012 5.2). A part whose body is
not an event line (a heartbeat, an unknown shape, a bad `index`) is **not** an error: it is counted in
`Stats::malformed_parts` and the stream goes on. The parser has no timers.
A clean end of the body is a failure too (note 3.2).

**The session** (`DahuaSource::next` drives it; nothing runs between calls, nothing is spawned):

| timeout | value | source |
|---|---|---|
| connect, each connection | 3 s (`CONNECT_TIMEOUT`) | ADR 0002 section 5 |
| request sent and whole response head received | 10 s (`RESPONSE_TIMEOUT`), absolute | our choice (ADR 0002 section 3: up to 1.5 s) |
| idle: no byte of the stream | 10 minutes (`IDLE_TIMEOUT`) | ADR 0012 5.2 as amended by #318; above the 330 s of note 3.2 |
| retry delay | 2 s doubling to 30 s with core's jitter | as for Baichuan; core `ConnectionPolicy` |
| stream up before the delay starts over | 30 s (`MIN_STABLE`) | our choice, core's default |

All deadlines are monotonic. Not built here: TCP keepalive, which the egress adapter sets (#787), and the `getSystemInfo` request of ADR
0012 5.2 (#794).

**What the idle timeout costs.** A camera with a quiet scene that sends nothing for 10 minutes is dropped and attached again. A motion
in progress at that moment closes as `source_lost`, and because the camera sends no state after a reconnect the rest of it is not
seen until its next edge (ADR 0007 open risk 5). A dead host or a stream that stalls takes up to 10 minutes to notice until #787.

| failure | kind | then |
|---|---|---|
| 401 or 403 to a request with the credential (`LoginRefused`), except the one stale nonce | `Auth` | ends: `SourceError::CredentialsRefused` |
| the connector denies a connection (mode or address class) | `Denied` | ends: `SourceError::EgressDenied`; nothing was dialled. `serve` tries a new source 15 minutes later ("In `serve`") |
| any other connector error, a reset, a close, the closing delimiter | `Refused` | retry |
| a timeout above | `Timeout` | retry |
| another status, a 403 before the login included (`Rejected`); a challenge that is not answered (`Challenge`); a stale nonce over the login limit (`StaleNonce`); a bad head, content type or framing; too many parts | `Protocol` | retry |
| no stored credential, or the vault failed (nothing dialled); a user name the header cannot carry (a control character; a colon for Basic); no random bytes; `next` dropped during an attempt (`Abandoned`) | `Other` | retry |

- The credential is looked up before each attempt. A `next` dropped during the lookup is no failure and no login: nothing was dialled,
  and the next call looks it up again at once.
- After an end every `next` returns the same error and the connector is not asked again. Only the owner of the source restarts it
  (#784, ADR 0012 5.4), by building a new one, which tries once.
- **Unconfirmed logins.** A request with the credential that got neither a 200 nor a refusal may have been a wrong password. Every such
  request is counted before its first byte is written, the answer to a stale nonce too, because the camera may count both. At most 2
  go out quickly (`MAX_QUICK_UNCONFIRMED_LOGINS`), which stays below a camera policy of 3 failed attempts in 30 s (note 10.5): from the
  second in a row on, the next one comes at least 15 minutes later (`UNCONFIRMED_LOGIN_WAIT`), at most 97 in the first 24 hours. Only a
  200 to the credential resets the count. `unconfirmed_logins()`, `login_hold()` and `slowed_logins` show it. Both numbers are our choice.
- **Residual: stale nonces after a lost login.** Over the limit a stale nonce is not answered, so a camera that calls the first nonce of
  every attempt stale comes back only once it accepts a first one. No source shows a Dahua camera that sends `stale=true` (note 10.3, Q9).
- **The login limits belong to one source.** They start at zero in a new source, while the camera locks per source address (note 10.5),
  whatever the channel. `serve` therefore shares them per host ("In `serve`").
- **A camera that accepts and then closes** is not logged in to in a loop: a stream shorter than 30 s, with or without events, does
  not start the delay over. That is at most 163 accepted logins in the first hour (one per 22.5 s, the shortest capped delay).
- `Lost` is yielded once per connection that had yielded `Connected`, after the signals that arrived before the failure. No `Inactive`
  is made up: the engine closes an open event as `source_lost` (ADR 0007 section 4).

**Motion** (note 5.1, 6, 8.1; ADR 0007 section 7): `VideoMotion` `Start` is `Active`, `Stop` is `Inactive`, for the `index` of the target (0 on a
single camera); an event without an index counts as the target's. A signal is yielded only when the level changes on this connection,
stamped with the time of the read that completed the part. Other codes and actions are counted (`ignored_events`), other channels too
(`other_channel_events`). A wall clock outside 2000 to 2099 drops the signal (`unstamped_signals`) and forgets the level, so the next event
is reported whatever it says. Residual: a `Stop` whose line cannot be read is a counted malformed part, like a heartbeat, and does not
end the connection. The level then stays `Active`, so the next `Start` is no change and is not yielded either, until a readable `Stop` or
the end of the connection; the engine closes the open event at its longest duration (#795).

### In `serve`
`crates/wardenlens-cli/src/wiring/events/vendor.rs` (`DahuaEvents`) runs the session, on a task of its own, with the same code as for
Baichuan (`docs/drivers/wardenlens-baichuan.md`, "In `serve`"): the connector at the default mode, the login read from the vault at every
attempt on the blocking pool, one read at a time for both protocols, the gate after a refused login (the latest 8 refused credentials, until
the camera accepts one; in memory only, so a restart of the service sends a refused credential once more), no source without a fingerprint
key, the new try
15 minutes after a denied connection, the logins that all cameras on one host and port share ("Several cameras on one host" there; the limit
here is 2; a camera that was connected before waits for the attempt under way, `RESPONSE_TIMEOUT` (10 s) when it hangs, and one wait of 15
minutes at most, whatever its siblings do; one that never connected yet goes after those that were not tried either: 10 s with one that never
answers, 46 minutes with 4, 3.5 hours with 15), and the log lines, by camera id only. What is particular to Dahua:

- **Which cameras.** Those whose catalogue entry has `[[events]]` with `source = "cgi"` and a port in its `dahua_cgi` protocol. The port is the
  entry's; an entry without one gets ONVIF if it lists that, else no source and a warning. An entry that also lists Baichuan events with a
  port gets Baichuan (one event session per camera).
- **Which channel.** The `index` of the camera's events is `channel=N` of its stored main stream path, minus 1; when that path has no usable
  one, the same of the first RTSP path of the catalogue entry. Usable is one `channel=` parameter with ASCII digits of 1 to 65535. With none
  in either there is no source and one warning. **This is an inference, not a fact of the note:** note 5.1 has request channel 1 as response
  channel 0 for the CGI, and that the RTSP path counts in the same way is assumed, not confirmed on a camera.
- **A wrong channel shows.** When motion events have arrived for other indexes and none for the camera's own, one warning per source says so:
  within a minute while the connection is up, or when it ends. The driver counts these events but does not keep their index, so the warning
  does not name it.
- **A new source forgets the nonce count.** After a denial (or a refusal) the count of answers to one nonce starts at 1 again, so a camera that
  still issues the same nonce and refuses a repeated count (note 10.3) could refuse a right login, which then waits for a changed credential.
- **A stale nonce** can take a second credential in one attempt. Where the host has room for one only, because a sibling or a replaced source
  had a login that failed, or because it is the one re-check of a credential that was refused for a sibling, `serve` stops that request on its connection: the attempt fails, and the next one waits 15 minutes.
- **A 200 without a login** ends neither the count of the host nor a refusal.
- **Residual: the nonce count is one per source**, not per host. A camera that issues one nonce to several channels and refuses a repeated
  count could refuse a right login. A sibling whose login had been accepted then sends it once more after 15 minutes; when that is accepted
  only the refused camera stays without events, until its credential changes.
- **Basic** only with the camera's own opt-in (`allow_basic_auth` of the registry, default off), the one its stream uses.
- **Stop.** The connection is closed; the protocol has no farewell.

## Security
- Credentials: read from the `CredentialSource` for one attempt and sent only over a connection to the configured host, as a Digest
  answer or, with the opt-in, in clear text as Basic (ADR 0012 5.2, note 10). The host is never taken from a response. A camera (or
  something in its place) that chooses the nonce can test passwords offline against the answer (ADR 0012 item 26).
- Secrets: no `Debug`, error or log line holds the host, port, user name, password, realm, nonce or answer; the crate logs nothing and
  hyper's own error text is not passed on. The `authorization` value is marked sensitive. **Wiped:** the MD5 output, the hex
  text of every hash (the hash of the password too), the answer text and the Basic plain text and base64 (all three reserved in full before
  they are written, so no copy is left by growing), and core's `SecretString`. **Not wiped:** the user name, the raw SHA-256 output (the
  type of `aws-lc-rs` cannot be wiped), the hash states of `md-5` and `aws-lc-rs`, which can hold password bytes, and the header value
  and hyper's write buffer, which hold the answer or, with Basic, the password.
- Crypto: MD5 from `md-5`, SHA-256 from `aws-lc-rs`, the client nonce from `getrandom`. Base64 is an encoding, written here
  because no base64 crate is among the crate's dependencies in ADR 0012 section 1.
- Hostile input: everything the camera sends is untrusted. No panic path (no indexing, no `unwrap`; `get`, saturating and
  checked arithmetic). The error messages name the observed cause and never carry the camera's bytes (SEC-6). The `data=` JSON
  is not parsed, so `;` and `=` in user-entered names (note 5.2, 4.4) cannot reach an event. An unknown code is `Code::Other`
  and is counted, never echoed.
- Residual (injection): because the delimiter decides where a part ends, a user-entered rule or region name (note 4.4, 5.2) that
  reaches the stream with a raw CR LF in it, followed by `--<b>`, headers and an event line, would be read as a new part and could
  forge an event (a `Stop` for another channel, say). Valid JSON cannot hold a raw control character in a string, so this needs
  firmware that does not escape control characters in names; the note does not say whether any does (open question below). The
  camera is the only writer of these bytes, so no privilege is gained, but a user who can name a rule would gain a way to inject
  events. Every such forged part still counts in `Stats::parts` and the cut part in `length_mismatches` when it had a length.
- Tolerance does not widen the caps: a missing or wrong `Content-Length` only changes where a part ends; the part cap, the
  header caps and the preamble cap hold in every form (tests below).
- A delimiter that begins with the boundary but continues with other text (for example `--myboundaryX`) is a
  `MalformedDelimiter` error, not text, because a boundary that is a prefix of another token is ambiguous.

## Test vectors
All synthetic, built from the note's section 12 guidance (lengths computed there: 37, 36, 41, 9, 128, 183). Live in
`crates/wardenlens-dahua/tests/` and the unit tests of `src/`.
| file | covers |
|---|---|
| `tests/parser.rs` | baseline stream (note 4.1 to 4.3, 5.1), every byte split, the caps at -1, exact and +1 (note 9, ADR 0012 5.2), bad headers, the 70-byte boundary (note 4.1), non-events, failure is final |
| `tests/tolerance.rs` | missing blank line and the heartbeat-then-event truncation (note 4.3), missing, longer, line-end-counting and shorter `Content-Length` (note 4.3), emit at once without a following delimiter but only after a line end follows the length (note 4.1, 4.3), a heartbeat without a blank line counted at its line end (note 4.3, 7.1), wrong lengths never cut an event (note 4.3), one delimiter rule table over the preamble, header and body states (note 4.1), delimiter variants and LF forms (note 4.1, 4.4, 4.2), multi-line JSON with `;` and `=` (note 5.2), echoed header before and between parts (note 3.3), the part cap in every form, action case and index (note 5.1, 6) |
| `tests/adversary_r2.rs` | adversary attacks on early emit, heartbeat latency, delimiter consistency and the caps (note 4.1, 4.3, 7.1, 12) |
| `tests/properties.rs` | arbitrary bytes never panic and never exceed the buffer cap; well-formed streams with hostile text agree with an independent model, in the baseline and in every tolerated form (spaced delimiter, LF, no blank line, each `Content-Length` form, action case); splits never change events or counters |
| `src/challenge/tests.rs` | every challenge form of note 10.1, every refused one, the choice between several, the 1 KiB limit, arbitrary bytes |
| `src/digest/tests.rs` | the MD5 and SHA-256 example of RFC 7616 3.9.1, escaping, the count (note 10.3), Basic (note 10.4) |
| `tests/source/` | `DahuaSource` against an in-memory CGI server with a paused clock: `login.rs` (note 2, 3.1, 10), `lookup.rs` (a held credential lookup), `lockout.rs` (note 10.2, 10.5), `events.rs` (note 3.3, 5, 6, 8.1), `liveness.rs` (note 3.2), `hostile.rs` (limits) |
| `src/event.rs` unit tests | action words, `data=` stop, malformed bodies (note 5.2, 6) |
Not covered by a vector, because the note holds no fact for it: an `HTTP/1.0` echo (Q12; the echo is skipped without being read), a reboot (Q10).

## Open questions for the researcher (the note is not edited here)
- Does any firmware write user-entered rule or region names (note 4.4, 5.2) into the `data=` JSON without escaping control
  characters (CR, LF)? The injection residual under Security depends on it.
- Does `channel=N` of the RTSP path (`/cam/realmonitor?channel=N`) count like the channel of a CGI request, so that its events have
  `index` N - 1 (note 5.1)? `serve` assumes so ("In `serve`").
- Is the body's line end (CRLF, note 4.3) sent in the same write as the body, or only with the next part? Early emit waits for
  that line end.

## Unsupported
Counted, never silent:
- `Code=` with a space after the equals sign (note 5.2, 1S, weak): the part is `malformed_parts`.
- `data=` before `action=`, or an `action` after `data=`: not read; a part with no `action` before `data=` is malformed.
- Other `Content-Type` than `text/plain` for a part: `UnexpectedContentType` (ADR 0012 5.2). A part with no `Content-Type`: `MissingContentType`.
- Delimiters other than the forms in note 4.1; a boundary with a trailing space (`Boundary::new` refuses it).
- Unknown codes (`Code::Other`, `other_codes`) and actions (`Action::Other`, `other_actions`); the codes of note 8.2 are all
  `Other`. The `data` payloads (note 8.1) are not decoded: nothing in the event model uses them yet.
- `heartbeat=`, a list of codes in `codes=` (note 2.4), HTTPS (note 2.1), `configManager.cgi`.
- Digest forms and schemes under "Authentication"; firmware that offers only Basic, unless the camera's opt-in is on (note 10.4).
