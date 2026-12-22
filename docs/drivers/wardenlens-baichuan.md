# wardenlens-baichuan

Protocol note: `docs/protocols/baichuan.md`   Ticket: #316 (epic #17)   ADR: 0012 section 5.1 (amended by #316)

This is the **codec** only: pure functions on bytes, no socket, no clock, no randomness. The TCP session, the login
sequence, keep-alive timing, backoff, the frame-rate cap, the `SignalSource` and the configurator are task #317 and
task #323. Section numbers below ("note 3.2") are the sections of the protocol note; the note has no separate fact ids.

## Supported

- Vendor protocol: Reolink Baichuan on the "media port", TCP, default port 9000 (note 2). The code names the protocol
  (`ProtocolKind::Baichuan`, ADR 0012 3), never a vendor or model string (ARCH-7).
- Models and firmware: **none observed by Wardenlens.** No camera was contacted for this crate and no capture was used.
  Reolink states the port is on by default for all its cameras except battery-powered ones and those in NVR kits (note 2,
  Reolink support page, confidence 2S plus Reolink). Whether a given model or firmware answers as the note describes is
  settled by #317 on a camera the owner lends, and recorded here.
- Header classes: `14 65`, `14 66` (20-byte header) and `14 64`, `00 00` (24-byte header) (note 3.2).
- Body encryption: none, the fixed-key XOR and AES-128-CFB128 (note 5). Reply level `03` is a **parameter**
  (`Level03Policy`, note 5.1, question Q2): the codec does not choose.

## Messages used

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

**Choices left to the session layer** (the codec keeps the raw value and takes a parameter; each is an open question of
the note): bytes 13 to 15 as `(stream, u16)` or a 24-bit counter (`Tag`, Q1); the channel byte, also the XOR offset
(`channel` argument of `encode_request`, Q3); level `03` (`Level03Policy`, Q2); the statuses that mean a refused login
(`classify_login_status`, default `DEFAULT_REFUSAL_STATUSES` = 400, 401, 406, Q4); the form of message 36
(`SetPortsForm::WholeElement` is the note's recommendation, Q9 is about replies). A choice is never made by reading the
sources the note cites.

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
| frame rate | **not in the codec** (no clock); ADR 0012 5.1 says 64 frames per second, enforced by #317 | |

The header is validated alone (magic, class, `body_len` against the cap, `payload_offset` against `body_len`) before any
body byte is awaited, so `parse_frame` never asks a caller to buffer more than header plus cap (note 9.5). All integer
arithmetic on wire values is checked or saturating; there are no `as` casts and no panics outside tests.

## Failure and reconnect

The codec has no timers and no state between calls. It reports: `HeaderError` (bad magic including the reversed magic,
unknown class, `body_len` over the cap, `payload_offset` beyond the body, truncation at end of stream), `CipherError`
(unsupported level, AES key missing, AES library failure), `XmlError` and `BodyError` (typed per cause, no payload in the
text), and `EncodeError`. The session layer (#317) maps them: a header error or an over-cap body ends the session and
reconnects with the ADR 0012 5.1 backoff; a refused login (`LoginStatus::Refused`) stops retrying until the credential
changes (ADR 0012 5.4). Until note Q4 is settled the session layer also stops after **any** non-200 login reply
status, `LoginStatus::Unexpected` included: a firmware may answer a wrong password with a status outside the refusal set,
and a retry loop would lock the account. The camera picks the encryption level (`Protection::from_level`); #317 records
the level it asked for and the level it got and counts a lower one as a downgrade (the codec sets no minimum).

Numeric elements (ports, `channelId`, `timeStamp`) accept ASCII digits only: no sign, no separator, and **no leading
zero** (`080` is refused, so a write-back is always the value as read; the note does not say cameras send leading
zeros). XML whitespace (space, tab, CR, LF) around the digits is indentation and is accepted; no other character counts
as whitespace in the crate (U+00A0, U+0085, U+3000 and the rest are refused).

A message id outside the subset is `Opened::Skipped(id)`: counted, body never decrypted or parsed (note 10.1).
Unknown XML elements, unknown tokens and a binary-data extension are ignored and counted, never fatal.

## Security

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

The empty-password key vector was computed with `openssl enc -aes-128-cfb` from the key string of note 9.3, independent of
the crate.

## Unsupported

Refused or ignored, and how it is counted: the reversed magic and any class other than the four of note 3.2 (the
`HeaderError`); the legacy login (never built); UDP transport and message 234 (out of scope, note 1 and 7.6); video, audio
and binary payloads (`parse_extension` reports `binary_data`, the session counts it); every message id outside the subset
(`Opened::Skipped`); elements not modelled in messages 33, 37 and the login reply (`ignored_elements`,
`unmodelled_elements`, `ignored_children`); a reply level `03` unless the session layer chooses a `Level03Policy`; status
codes 201 and 300 on a login reply (`LoginStatus::Unexpected`, note 3.4).
