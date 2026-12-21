# wardenlens-dahua
Protocol note: docs/protocols/dahua-cgi.md   Ticket: #282 (parser; the connection, Digest and liveness are #318)

What this crate implements today: the pure, incremental parser of the `eventManager.cgi?action=attach` response body
(`Boundary`, `Parser`, `Event`). It does no I/O, holds no credentials and has no clock. The request, HTTP Digest, the
liveness probe and the reconnect loop are #318; their sections below say what is decided and what is not built yet.
Every wire fact below cites the note (`note N.N` = a section of `docs/protocols/dahua-cgi.md`); a fact the note lacks is
not used. ADR 0012 5.2 is the contract; it is amended by #282 (header and 5.2) for the tolerance below.

## Supported
- Catalogue terms (`cameras/FORMAT.md`): Dahua `IPC-HFW4431R-Z` (`cameras/dahua/ipc-hfw4431r-z.toml`, `support = partial`):
  `dahua_cgi` events `motion` and `client_disconnect` observed (ADR 0002 section 3). The catalogue lists no firmware family
  for it, so none is claimed here.
- Other models and firmware: framing variants seen on other firmware families (note 11.1) are tolerated as below, but are
  not confirmed on a model of ours; nothing is claimed for them.

## Messages used
| message | what the parser does | note |
|---|---|---|
| response body of `GET /cgi-bin/eventManager.cgi?action=attach&codes=[All]` (built by #318) | parsed; the request itself is #318's | note 2.1, 2.2, 2.3 |
| `Content-Type: multipart/x-mixed-replace; boundary=<b>` | `Boundary::from_content_type` reads `<b>` (a quoted value too); at most 70 bytes of RFC 2046 `bchars` | note 3.1, 4.1 |
| delimiter line `--<b>`, `-- <b>`, closing `--<b>--` / `-- <b>--` | a part starts at a delimiter that begins a line; the closing form ends the stream | note 4.1 |
| part headers `Content-Type: text/plain`, `Content-Length: <n>` | `Content-Type` must be `text/plain` (parameters ignored); `Content-Length` optional, decimal, no space needed after the colon; names are case-insensitive; other headers ignored | note 4.2 |
| the body line `Code=<code>;action=<action>;index=<n>` | the first three `;` fields, read from the first non-empty line; the `data=` JSON is never read or split | note 5.1, 5.2 |
| actions `Start`, `Stop`, `State`, `Pulse` | compared case-insensitively; anything else is `Action::Other` and counted | note 6 |
| codes `VideoMotion`, `VideoMotionInfo`, `RtspSessionDisconnect` | typed; every other code is `Code::Other` and counted, never reflected | note 8.1, 8.2 |
| heartbeat part (`Heartbeat`, 9 bytes) | has no `Code=`, so it is a counted malformed part; #318 reads `Stats::parts` as "the connection is alive" | note 7.1 |

Where the parser accepts each framing quirk (the tolerance, below) is the main behaviour of this crate.

### Tolerance (controller ruling #282 on note Q4, amends ADR 0012 5.2)
| form | accepted how | note |
|---|---|---|
| no blank line after the headers | the header block ends at the first line that is not `Name: value` (a token name, a colon); that line is the first body line. The test is made at the first byte that cannot belong to a header name, so a body that starts `Code=` is recognised at once; a token-only line (a heartbeat) at its line end. A line that begins `-` is judged only at its line end, because it may be a delimiter | note 4.3 |
| headers run into the next delimiter | the end-of-headers search never crosses a delimiter line: the part has no body, is counted malformed, and the next part is whole (the truncation of an event to a heartbeat's length cannot happen) | note 4.3 |
| `Content-Length` missing | allowed; the part ends at the next delimiter, so its event is emitted with that delimiter, not before | note 4.3 |
| `Content-Length` longer than the body | the delimiter wins: the body is what precedes the delimiter's line end; counted in `Stats::length_mismatches` | note 4.3 |
| `Content-Length` counts the line end | emitted at that length, the line end is not body; counted | note 4.3 |
| `Content-Length` shorter than the body | see "Early emit" below; counted, never fatal | note 4.3 |
| non-numeric `Content-Length`, or a duplicate | still an error (`InvalidContentLength`, `DuplicateHeader`) | note 4.3 |
| delimiter `-- <b>` | the one recorded variant: `--`, one space, the boundary. Two spaces, a tab, a leading space or trailing text are not delimiters (a trailing byte after `--<b>` is `MalformedDelimiter`) | note 4.1 |
| LF-only line ends | accepted for delimiter, headers, blank line and the line end before a delimiter | note 4.4, 4.3 |
| `Content-Length:9` | accepted (spaces and tabs around the value are trimmed) | note 4.2 |
| echoed response header (the `HTTP/1.1 200 OK` block) | **before the first part**: skipped as preamble (RFC 2046), at most 8 KiB, nothing buffered. **Between parts** (note Q2 is open): accepted too, because the delimiter is authoritative: the block becomes trailing bytes of the part before it, counted in `length_mismatches`, bounded by the 8 KiB part cap. It is never parsed | note 3.3, Q2 |

### Early emit
The camera writes a part's delimiter before the part and nothing after its body until the next part is ready (note 4.1), so
waiting for the next delimiter would hold every event back by one event or heartbeat interval, and on firmware that does not
honour `heartbeat=` (note 7.2) for minutes. A part with a `Content-Length` is therefore emitted as soon as that many body
bytes have arrived. The bytes after it are checked against "line end, then delimiter"; anything else is skipped to the
delimiter and counted. The decision depends only on the bytes, never on how they were split. Residual: a length that is shorter
than the event line itself (not seen on any device, note 4.3) emits the cut event (usually a malformed part). This is the one
place where `Content-Length`, not the delimiter, decides the body.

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
| parts per second | 256 (ADR 0012 5.2); needs a clock, so it is #318's, reading `Stats::parts` | #318 |
The 8 KiB figures are far above every measured part (about 190 bytes, note 9); whether IVS or traffic parts reach them is
note Q6. A failed delimiter candidate (a line that begins like the delimiter) counts against the part cap.
After any framing error the parser is finished: it returns the same error for every later call and holds no buffered bytes.

## Failure and reconnect
Parser level (this crate): a framing `Error` means close the connection and reconnect (ADR 0012 5.2). A part whose body is
not an event line (a heartbeat, an unknown shape, a bad `index`) is **not** an error: it is counted in
`Stats::malformed_parts` and the stream goes on. The parser has no timers.
Decided in ADR 0012 5.2 and built in #318, not here: TCP keepalive 30/10/3, the 60 s `magicBox.cgi?action=getSystemInfo`
probe (read-idle is not a signal, note 7.2 and 11), two consecutive failures emit `Lost`, `CredentialsRefused` ends the session,
a close with no event is a failure, not a result (note 3.2), no total timeout on the stream (note 11), backoff on reconnect.
A clean end of body is the caller's to treat as a failure (note 3.2).

## Security
- Credentials: none in this crate. #318 sends them only to the configured camera host over HTTP Digest (ADR 0012 5.2, note 10).
- Hostile input: everything the camera sends is untrusted. No panic path (no indexing, no `unwrap`; `get`, saturating and
  checked arithmetic). The error messages name the observed cause and never carry the camera's bytes (SEC-6). The `data=` JSON
  is not parsed, so user-entered names (note 5.2, 4.4) cannot reach an event. An unknown code is `Code::Other` and is counted,
  never echoed.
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
| `tests/tolerance.rs` | missing blank line and the heartbeat-then-event truncation (note 4.3), missing, longer, line-end-counting and shorter `Content-Length` (note 4.3), emit at once without a following delimiter (note 4.1), delimiter variants and LF forms (note 4.1, 4.4, 4.2), multi-line JSON with `;` and `=` (note 5.2), echoed header before and between parts (note 3.3), the part cap in every form, action case and index (note 5.1, 6) |
| `tests/properties.rs` | arbitrary bytes never panic and never exceed the buffer cap; well-formed streams with hostile text agree with an independent model, in the baseline and in every tolerated form (spaced delimiter, LF, no blank line, each `Content-Length` form, action case); splits never change events or counters |
| `src/event.rs` unit tests | action words, `data=` stop, malformed bodies (note 5.2, 6) |
Not covered by a vector, because the note holds no fact for it: `Transfer-Encoding: chunked` (note Q3: the HTTP layer must
hand the parser the de-chunked body), an `HTTP/1.0` echo (Q12; the echo is skipped without being read), a reboot (Q10).

## Unsupported
Counted, never silent:
- `Code=` with a space after the equals sign (note 5.2, 1S, weak): the part is `malformed_parts`.
- `data=` before `action=`, or an `action` after `data=`: not read; a part with no `action` before `data=` is malformed.
- Other `Content-Type` than `text/plain` for a part: `UnexpectedContentType` (ADR 0012 5.2). A part with no `Content-Type`: `MissingContentType`.
- Delimiters other than the forms in note 4.1; a boundary with a trailing space (`Boundary::new` refuses it).
- Unknown codes (`Code::Other`, `other_codes`) and actions (`Action::Other`, `other_actions`); the codes of note 8.2 are all
  `Other`. The `data` payloads (note 8.1) are not decoded: nothing in the event model uses them yet.
- Everything of #318 (Digest, `heartbeat=` and `codes=` handling, note 2.4 refusals) is not in this crate yet.
