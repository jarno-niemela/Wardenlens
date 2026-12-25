# wardenlens-baichuan

Protocol note: `docs/protocols/baichuan.md`   Ticket: #316 (epic #17)   ADR: 0012 section 5.1 (amended by #316)

Two layers: the **codec** (#316: pure functions on bytes, no socket, no clock, no randomness) and the **session** (#317:
`BaichuanSource`, a core `SignalSource` for motion on the `Baichuan` channel). The session opens no socket: it asks the
injected `Connector` (ADR 0014) for a stream, and takes both clocks, the jitter and the `CredentialSource` as parameters.
`wardenlens serve` runs one session per camera whose catalogue entry lists Baichuan events (#783, "In `serve`" below).
The configurator is task #323. Section numbers below ("note 3.2") are the sections
of the protocol note; the note has no separate fact ids.

## Supported

- Vendor protocol: Reolink Baichuan on the "media port", TCP, default port 9000 (note 2). The code names the protocol
  (`ProtocolKind::Baichuan`, ADR 0012 3), never a vendor or model string (ARCH-7).
- Models and firmware: **none observed by Wardenlens.** No camera was contacted for this crate and no capture was used.
  Reolink states the port is on by default for all its cameras except battery-powered ones and those in NVR kits (note 2,
  Reolink support page, confidence 2S plus Reolink). Whether a given model or firmware answers as the note describes is
  settled on a camera the owner lends, and recorded here; #317 contacted none, so its choices ("Session choices" below) are **unmeasured**.
- Header classes: `14 65`, `14 66` (20-byte header) and `14 64`, `00 00` (24-byte header) (note 3.2).
- Body encryption: none, the fixed-key XOR and AES-128-CFB128 (note 5). Reply level `03` is a **parameter**
  (`Level03Policy`, note 5.1, question Q2): the codec does not choose.

## Messages used

The session uses every row but 36 and 37, which are for the configurator (#323). It reads only the status of the replies to
the login and to 31 and 93: it never calls `parse_login_reply` or `parse_link_type`.

| message | direction | codec item | note |
|---|---|---|---|
| 1 nonce request (20-byte header, no body) | send | `Request::NonceRequest` | 6.1 step 1 |
| 1 nonce reply | receive | `parse_nonce_reply`, `Nonce` | 6.1 step 2 |
| 1 modern login | send | `Request::Login`, `user_digest`, `password_digest`, `aes_key` | 6.1 step 3, 6.2, 5.3 |
| 1 login reply | receive | `parse_login_reply`, `classify_login_status` | 6.1 step 4, 3.4 |
| 31 subscribe (header-only) | send | `Request::Subscribe` | 7.2 |
| 33 alarm push | receive | `parse_alarm_events` | 7.3 |
| 37 get service ports (header-only) | send | `Request::GetPorts` | 7.4 |
| 37 reply | receive | `parse_service_ports` | 7.4 |
| 36 set service ports | send | `Request::SetPorts`, `set_ports_body`, `SetPortsForm` | 7.5 |
| 93 keep-alive (header-only) | send | `Request::KeepAlive`; reply body `parse_link_type` | 7.6 |
| 2 logout, **credential-free form only** | send | `Request::Logout` | 7.7 |
| extension segment | receive | `parse_extension` (`binaryData` flag only) | 3.5, 4 |

Nothing else is built. Every request has `payload_offset` 0 and no extension (note 3.5). The login request is always
XOR (or plain at level 0), never AES, whatever was negotiated (note 5.3; `Session::cipher_for`).

**Choices the codec leaves to the session layer** (it keeps the raw value and takes a parameter; each is an open question
of the note). A choice is never made by reading the sources the note cites.

**Session choices** (all unmeasured on a real camera):

| question | choice | reason |
|---|---|---|
| Q1, bytes 13 to 15 | byte 13 is 0, bytes 14 and 15 a u16 counter from 0 per connection (`Tag::from_parts`) | one of the two layouts in use (note 3.3) |
| Q2, level `03` | refused (`Level03Policy::Reject`), before any digest is sent | the note's recommendation (note 5.1) |
| Q3, channel byte | 0 in every request, message 31 included | as Q1 (note 3.3, 7.2) |
| Q4, refused login | **every** answer but a 24-byte header with status 200 | ADR 0012 5.1 and 5.4: a retry could lock the account |
| Q5, first push | nothing is assumed: the first push after `Connected` is reported whatever it says; one that comes before the reply to message 31 is reported right after `Connected` | ADR 0007 section 7, note 7.2 |
| Q8, idle session | message 93 after 30 s | ADR 0012 5.1, note 7.6 |

A reply is matched to its request by message id, channel byte and number (note 3.3); one that does not match is skipped
and counted. One exception: while the login is unanswered, a message 1 with a 24-byte header and a status other than 200 that
does not match is also remembered, and is the refusal if the attempt ends without a 200 that does match (Q1 and Q3 are
unmeasured, so a camera may echo less than we expect). The header of that 200 is enough to clear it; if the body is cut off, the
login stays unconfirmed.

## Limits

| item | value | why |
|---|---|---|
| `body_len` before login | 16 KiB (`MAX_BODY_PRE_LOGIN`) | largest pre-login message is the login reply, 1,582 and 2,949 bytes seen (note 10.2); more than five times |
| `body_len` after login | 256 KiB (`MAX_BODY_POST_LOGIN`) | a 100-channel message 33 push is about 24 KB (note 3.3, 10.2); ten times; unknown pushes are skipped inside it; a longer body ends the session |
| outgoing message | 38,000 bytes with the header (`MAX_OUTGOING_MESSAGE`) | the camera closes the connection above 40,000 (note 10.2) |
| XML depth, elements, text, attribute | 64, 4,096, 4,096 bytes, 256 bytes | ADR 0012 5.1 (the `onvif` limits); DOCTYPE refused; only the five predefined entities and numeric references resolve; the declaration only at byte 0 |
| XML whitespace (note 8) | free beside children | indentation before, between and after child elements is neither stored nor counted; a leaf's whitespace is its text, counts, and is checked against the 4,096-byte cap when the element closes; CDATA is checked like text (characters and cap); whitespace means space, tab, CR, LF only |
| message 33 | 128 events, 16 tokens per field, 64 bytes per token | ADR 0012 5.1 bounds; the rest is counted (`skipped_events`, `dropped_tokens`) |
| nonce | 1 to 64 bytes of printable ASCII except `<`, `>`, `&` | note 6.1; checked before the hash |
| frame rate | 64 whole frames per one-second window (`MAX_FRAMES_PER_SECOND`) | ADR 0012 5.1; the rest is dropped unread and counted (`dropped_frames`). A dropped message 33 ends the session once the login is accepted, because it may have been a stop. A message 1 is never dropped before the login is accepted, because it may be the refusal |
| receive buffer | one incomplete frame (header plus the cap of the stage) plus one 4 KiB read | our choice; a frame is taken out before more is read |
| levels pushed before the reply to 31 | 2: the first motion and the last level | our choice: a short motion does not vanish behind its stop |
| logins | at most 4 in any 60 s (`MAX_LOGINS_PER_WINDOW`), accepted ones included; after 3 unconfirmed in a row (`MAX_QUICK_UNCONFIRMED_LOGINS`) at least 15 minutes from one login to the next (`UNCONFIRMED_LOGIN_WAIT`) | ADR 0012 5.1 as amended by #317; the 3 and the 15 minutes are **our choice**, no source gives the camera's lock-out threshold |
| queued items | 3 (`Connected` and two early levels) | the source reads only when it has nothing to yield, so a slow caller slows the camera, not the memory |

The header is validated alone (magic, class, `body_len` against the cap, `payload_offset` against `body_len`) before any
body byte is awaited, so `parse_frame` never asks a caller to buffer more than header plus cap (note 9.5). All integer
arithmetic on wire values is checked or saturating; there are no `as` casts and no panics outside tests.

## Failure and reconnect

**The codec** has no timers and no state between calls. It reports `HeaderError` (bad magic including the reversed magic,
unknown class, `body_len` over the cap, `payload_offset` beyond the body, truncation at end of stream), `CipherError`
(unsupported level, AES key missing, AES library failure), `XmlError` and `BodyError` (typed per cause, no payload in the
text), and `EncodeError`.

**The session** (`BaichuanSource::next` drives it; nothing runs between calls):

| state | does | leaves by |
|---|---|---|
| waiting | sleeps until the retry core's connection state chose, or until the login limits allow the next login (`login_hold()`) if that is later | connecting |
| connecting | waits for the credential, asks the connector (purpose `camera`, a new request every time) | nonce; a failure |
| nonce | sends message 1 asking for level `12`, records the level the camera chose | login; a failure |
| login | wipes the credential after the digests, sends the login **once** | subscribing on 200; **ended** on any other answer; a failure (unconfirmed login) |
| subscribing | sends message 31 | live on 200 (yields `Connected`); a failure |
| live | reads pushes, sends message 93 when idle | a failure (yields `Lost`) |
| ended | returns the same error for ever and never asks the connector again | never |

| timeout | value | source |
|---|---|---|
| connect | 3 s (`CONNECT_TIMEOUT`) | ADR 0012 5.1 |
| nonce reply, login reply, reply to 31, each | 10 s (`REPLY_TIMEOUT`), one absolute deadline | ADR 0012 5.1 (login reply, operation reply) |
| idle before message 93 | 30 s after the last whole frame (`IDLE_BEFORE_KEEP_ALIVE`) | ADR 0012 5.1, note 7.6 |
| answer to message 93 | 10 s (`KEEP_ALIVE_REPLY_TIMEOUT`); any whole frame will do | ADR 0012 5.1; "any frame" is our choice |
| one write | 10 s (`WRITE_TIMEOUT`) | our choice |
| the one read after a login write that failed or timed out | 100 ms | our choice: only for an answer that has already arrived |
| logout and end of stream in `close`, each | 1 s (`CLOSE_TIMEOUT`) | our choice |
| retry delay | 2 s doubling to 30 s with core's jitter; the count starts over after 30 s up | ADR 0012 5.1; core `ConnectionPolicy` |

All deadlines are monotonic. A silent or dripping camera is therefore dropped 40 s after its last whole frame: bytes that do
not complete a frame move no deadline. TCP keepalive (30/10/3, ADR 0012 5.1) is **not set**: the source sees a stream, not
a socket, so that belongs to the egress adapter (#787).

| failure | kind | then |
|---|---|---|
| login answered with a status other than 200 (`LoginRefused`), judged from the first 20 header bytes: the body may be missing or over the cap | `Auth` | ends: `SourceError::CredentialsRefused` |
| login answered without a status: a 20-byte header or an unknown class (`LoginNotAccepted`) | `Auth` | ends: `SourceError::CredentialsRefused` |
| a status other than 200 on a message 1 that does not match the login, and then no matching 200 (`LoginRefused`) | `Auth` | ends: `SourceError::CredentialsRefused` |
| the connector denies the request (mode or address class) | `Denied` | ends: `SourceError::EgressDenied`; no connection was made. `serve` tries a new session 15 minutes later ("In `serve`") |
| any other connector error, reset, close between frames | `Refused` | retry |
| a timeout above | `Timeout` | retry |
| a refused header (over the cap, bad magic, end of stream inside a frame), level, nonce or body; a non-200 reply to 31 or 93; a reply to the nonce request in the wrong form; a push that may have hidden a stop (`PushDropped`, `UnreadableEvent`) | `Protocol` | retry |
| no stored credential, or the vault failed | `Other` | retry, nothing dialled |
| `next` was dropped during an attempt and called again (`Abandoned`) | `Other` | retry, after the same waits |
| `next` was dropped while message 93 was written and called again (`KeepAliveAbandoned`) | `Other` | retry |

- After an end the state reads `Degraded` with the kind and a retry that is never due. Only the owner of the source
  restarts it (ADR 0012 5.4), by building a new one; "In `serve`" says when.
- A status on the reply to the **nonce** request is a protocol failure, not a refusal: no credential has been sent yet.
- **Unconfirmed logins.** The note says a failed login has a status (note 6.1 step 4), but a camera may also close, stay silent
  or send something unreadable. A login whose write started and that got neither a 200 nor a refusal is *unconfirmed*. It is
  counted before its first byte is written, so a cancelled `next` counts too. The source does not end (a flaky link looks the
  same): the first two are retried with the backoff, and from the third in a row on the next login comes at least 15 minutes
  after the last one. That is at most 98 logins in the first 24 hours and 96 a day after that. Only a 200 resets the count;
  failures before the login is written neither count nor reset. `unconfirmed_logins()` is the count, `login_hold()` the time
  before which nothing is sent, and `slowed_logins` counts the long waits. A camera that accepts and then drops is held by the
  limit of 4 logins in 60 s.
- **A refusal during the login write** is final too: when the write fails or times out, what has already arrived is judged.
- **The login limits live in one source** and start at zero in a new one. An owner must not rebuild a source freely, and never by
  itself after `CredentialsRefused`: each new source may send a few logins at once again.
- **A refusal in flight can be lost** when `next` is dropped after the camera sent it and before the source read it. The login then
  counts as unconfirmed, so the limits above bound how often it is sent again. A refusal that was read is kept, also through `close`.
- **A push that may have been a stop is never lost silently.** The session ends, so `Lost` closes the event, when a message 33 is
  over the frame rate, when it announces a binary payload (which is counted and never read), when its body is not a bounded XML
  document, and when no readable event of the channel says `MD` and an event that is or may be of the channel has no usable
  `channelId` or `status`, has more than one of either, has a truncated `status` list, or is past the 128th. `MD` is
  kept wherever it stands in the list. An unusable event of another channel is only counted.
- `Lost` is yielded once per connection that had yielded `Connected`. No `Inactive` is made up: the engine closes an open
  event as `source_lost` (ADR 0007 section 4).
- `close` sends message 2 in the credential-free form and ends the source with `SourceError::Closed`. Dropping the source
  closes the connection without a logout.

**Motion** (note 7.3): `MD` among the `status` tokens of any event of the configured `channelId` (0 unless the owner says
otherwise) is `Active`; events of that channel without it, `visitor` alone included, are `Inactive`. `AItype` is never used
(#78). A signal is yielded only when the level changes on this connection, stamped with the time of the read that completed
the push. A wall clock outside 2000 to 2099 drops the signal (`unstamped_signals`) and forgets the
level, so the next push is reported whatever it says.

Numeric elements (ports, `channelId`, `timeStamp`) accept ASCII digits only: no sign, no separator, and **no leading
zero** (`080` is refused, so a write-back is always the value as read; the note does not say cameras send leading
zeros). XML whitespace (space, tab, CR, LF) around the digits is indentation and is accepted; no other character counts
as whitespace in the crate (U+00A0, U+0085, U+3000 and the rest are refused).

A message id outside the subset is `Opened::Skipped(id)`: counted, body never decrypted or parsed (note 10.1).
Unknown XML elements and unknown tokens are ignored and counted, never fatal. A binary-data extension is counted, never switches the
session to binary mode (note 4), and on a message 33 ends the session, which is our choice (above).

### In `serve`

`crates/wardenlens-cli/src/wiring/events/vendor.rs` (`BaichuanEvents`) runs the session, on a task of its own (#783):

- **Which cameras.** Those whose catalogue entry has `[[events]]` with `source = "baichuan"` and a port in its `baichuan`
  protocol. The port is the entry's; an entry without one gets the next channel it lists that is usable (Dahua CGI
  with a port, then ONVIF), else no source and a warning. An entry that lists more than one gets Baichuan only (one event
  session per camera). `channelId` is 0.
- **Connector.** The egress adapter at the default mode, `privacy`, until #357 passes the effective mode. A camera at a
  public address is therefore denied.
- **Denied connection.** One wrong answer of the resolver (`0.0.0.0`, a public address) is enough for a denial, so a new session is tried
  15 minutes later, and again for as long as it is denied. A name is looked up once per try, an address in the configuration never; what is
  denied is not dialled. The log has one warning per change, not per try (the connector's own `egress` line is written for every request).
  The unconfirmed logins of the replaced sessions still count ("Several cameras on one host"). A refused login stays refused.
- **Several cameras on one host** (the channels of a recorder) and port share their logins, because a host may lock a source address: one
  attempt at a time, from before the credential is read until the source is connected or has failed; a credential that was refused for one is
  not sent for another (a warning says so), except once, 15 minutes later, by a camera whose latest login was accepted with it; and failed
  logins (without an answer, or refused for another camera) are counted for the host, so from the third in a row on
  (`MAX_QUICK_UNCONFIRMED_LOGINS`) the next one, of whichever camera, comes 15 minutes later (`UNCONFIRMED_LOGIN_WAIT`). An accepted login whose
  source connects ends the count.
  **What a sibling that never answers costs:** a camera that was connected before is next when the wait is over, so it waits for the attempt
  under way (`REPLY_TIMEOUT`, 10 s; steps that are each answered late add up) and one wait of 15 minutes, however many such siblings there are.
  One that never connected yet goes after those that were not tried either: 10 s with one, 31 minutes with 4, 3.3 hours with 15. The limit of
  4 logins in 60 s stays one per session, so more cameras than that can log in at once when their logins are accepted (ADR 0012 5.4, amended by #784).
- **Credential.** `cam:<id>:credential`, read from the vault at every attempt, so a changed one needs no restart. The key
  file and the vault are opened for each read. Reads run on the blocking pool, **one at a time** in the process, and a read
  waits at most 4 s, its turn included (`LOOKUP_WAIT`). Then the vault counts as busy: a failure of kind `Other`, so the
  backoff, nothing dialled. A stop does not wait for a read; an abandoned one ends in the pool, and the next waits for that.
- **Refused login.** The session is replaced by a new one behind a gate that compares the stored credential, as the keyed
  fingerprint of ADR 0012 5.4, with the refused ones at every reconnect tick. While it is one of them nothing is dialled; a
  different one is tried. The latest 8 refused ones are kept until the camera **accepts** a login and its subscription: a
  credential that was stored but never tried, or was refused too, does not free an earlier one. They are in memory only:
  **after a restart of the service a refused credential is sent once more.** There is no admin retry yet (#324). A credential
  that is changed while the session waits out unconfirmed logins is used when that wait is over, up to 15 minutes later. **The login limits start over** in the session built after a
  refusal, so a credential changed right then can add its own quick logins to those of the old one, more than 4 in 60 s
  together (#793).
- **No fingerprint key.** If the system gives no random bytes for it at start-up, an error is logged, these cameras get no
  event source (a warning each), and everything else runs.
- **Log**, by camera id: an error for a refused login; a warning for each unconfirmed login, with the count of the host, which says so when the next
  one waits 15 minutes; one warning when the credential is missing or unreadable; a debug line for each downgraded login.
- **Stop.** `close` runs on a clean stop, for all cameras at once, inside the shutdown deadline.

## Security

- **Downgrade.** The camera picks the level. The session accepts `00` and `01`, exposes the level asked for and the level received
  (`encryption()`) and counts it (`downgraded_logins`). Those levels give no protection against someone on the LAN; the home
  network is trusted, by owner ruling of 2026-12-22.
- **Credential in the session.** Read from the `CredentialSource` for one attempt, before the connector is asked; the user
  name and password are wiped as soon as the digests and the key are made, and on every earlier failure. The request bytes
  that hold the digests and the decrypted nonce reply are wiped too. `Debug` of the source and of `Target` shows the camera
  id only; no `SessionError` holds an address, a camera name or the vault's own error text.
- **Secrets.** `Nonce`, `LoginDigest`, `AesKey` and `Request` print no value in `Debug`; no error text carries a password,
  digest, nonce or key; `Frame` and `OpenBody` print ids and lengths, never body bytes. **Wiped** on drop or return: the
  raw and hex digest arrays inside `md5_hex` and `digest31`, the local AES key array in
  `aes_key`, `Nonce`, `LoginDigest`, `AesKey`, the plaintext login body (`login_body` returns
  `Zeroizing<Vec<u8>>`, built in one allocation so it never grows, and `encode_request` seals it from there into a wiped
  buffer), and the copy `seal` makes. **Not wiped:** the caller's `&str` password and user name; the nonce's copy in the text of the
  parsed nonce reply (`parse_nonce_reply`); the stack copies of the arrays `hex_upper` and `md5_hex` return by value;
  the `Vec` that `unseal`
  and `Frame::open` return (the caller's decrypted reply); the finished request frame `encode_request` returns (the
  digests under the public XOR key). The password is only fed to MD5 (`user_digest`,
  `password_digest`, `aes_key` take `&str`). **Residual:** the `md-5` crate has no `zeroize` support, so its 64-byte block
  buffer, which can hold password bytes, is not wiped (ADR 0012 crypto item 24).
- **Crypto.** MD5 from `md-5`; AES-128-CFB128 from `aws-lc-rs` (`cfb128`, `less_safe_encrypt` with the fixed IV); the XOR is
  eight constant bytes (note 5.2, 5.3). The fixed IV and the weak digest are protocol facts, not choices (ADR 0012 4.4 items
  24 and 25). **There is no client nonce**: the protocol has none, so the crate depends on no random source.
- **Never sent.** The legacy login with unsalted MD5 of the user name and password (note 6.1), the logout that carries the
  plain-text user name and password (note 7.7), a write of the Baichuan service port (`ServiceKind::Server` is refused by
  `set_ports_body`, ADR 0012 section 2), a switch to binary mode (note 4).
- **XML.** Only digests (hex), integers and fixed names are written, so nothing needs escaping and no value can inject
  markup. Replies are parsed with the bounds above.

## Test vectors

Synthetic only (user `wl-user`, password `correct horse`, nonce `WLTESTNONCE00001`); no capture, host, serial or real
credential. Each test names its note section in a comment.

| file | covers |
|---|---|
| `crates/wardenlens-baichuan/tests/vectors.rs` | note 9.1 header bytes, 9.2 XOR table and segment restart, 9.3 digests and AES key, 9.4 AES vector and fresh IV, 5.1 level table, 5.3 login-always-XOR table, 3.4 status table, 6.1 and 7.5 and 7.7 request bodies |
| `crates/wardenlens-baichuan/tests/bodies.rs` | 7.3 status and `AItype` tables, caps, 7.4 six elements and invalid values, 7.5 forms, 6.1 nonce table, 3.5 and 7.6 documents, the XML limits at -1, exact and +1 |
| `crates/wardenlens-baichuan/tests/limits.rs` | 3.2 all 65,536 class pairs, 3.6 bad magic, caps per stage, 3.5 offsets, every truncation, 10.1 unknown ids |
| `crates/wardenlens-baichuan/tests/proptests.rs` | 9.5 arbitrary and truncated input, a header oracle, round trips for every request and protection, cipher inverses, hostile multibyte text in well-formed XML |
| `crates/wardenlens-baichuan/tests/redaction.rs` | SEC-6 over every type and error |
| `crates/wardenlens-baichuan/tests/round2.rs` | 7.3 and 7.4 numbers (ASCII digits, no leading zero, XML whitespace only), 8 indentation and leaf cap, 8 declaration at byte 0, SEC-6 `Debug` of frames and opened bodies, 6.1 login body buffer, 3.6 empty final buffer |
| `crates/wardenlens-baichuan/tests/adversary.rs` | verifier tests: status case, idle events, second root, `+80`, `Debug` of a login frame |
| `crates/wardenlens-baichuan/tests/adversary_r2.rs` | verifier tests: non-XML spaces in numbers and outside the root, declaration after whitespace, whitespace cap boundary, CDATA beside children, child-lookup cost ratios (TEST-5(c): alternating samples, minimum of seven, 1 ms floor, bound 10x) |
| `crates/wardenlens-baichuan/tests/source/` | the session against a scripted in-memory camera built from the codec, on a paused clock: `events.rs` (7.3, 7.2, 4, 10.1), `login.rs` (6.1, 6.2, 5.1, 9.1, 9.3, 3.3, 3.4, every ending of the source), `liveness.rs` (7.6, 7.7, timeouts, backoff, a dripping peer), `lockout.rs` (6.1 step 4, 3.2, 3.3: every reply that ends the source, and exact login times over a simulated day), `adversary_317.rs` (verifier tests), `hostile.rs` (3.6, 10.2, truncation at every byte, the frame rate, a flood, arbitrary input) |
| `crates/wardenlens-cli/src/wiring/events/vendor/tests.rs`, `crates/wardenlens-cli/src/commands/serve/sources/tests.rs`, `crates/wardenlens-cli/src/wiring/tests/baichuan_783.rs` | the session as `serve` runs it, against a fake camera built from the codec (6.1, 7.2, 7.3, 7.7), in memory and on loopback |

The empty-password key vector was computed with `openssl enc -aes-128-cfb` from the key string of note 9.3, independent of
the crate.

## Unsupported

Refused or ignored, and how it is counted: the reversed magic and any class other than the four of note 3.2 (the
`HeaderError`); the legacy login (never built); UDP transport and message 234 (out of scope, note 1 and 7.6); video, audio
and binary payloads (`parse_extension` reports `binary_data`; on a message 33 the session counts it and ends); every message id outside the subset
(`Opened::Skipped`); elements not modelled in messages 33, 37 and the login reply (`ignored_elements`,
`unmodelled_elements`, `ignored_children`); a reply level `03` (the session refuses it); person, vehicle and animal events from `AItype` (#78); status
codes 201 and 300 on a login reply (`LoginStatus::Unexpected`, note 3.4).
