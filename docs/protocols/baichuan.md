# Baichuan protocol note (Reolink "media port", TCP 9000)

Status: draft   Ticket: #316 (epic #17), #946 (epic #945: 7.8 to 7.21)   Written: 2026-12-20, extended 2027-01-01, from public material only.
Audience: the implementer of `wardenlens-baichuan`, who writes the codec from this note alone.

## 0. Provenance and clean-room rules

- **Owner ruling (2026-12-20, on #316):** the protocol facts may be learnt from any public material, neolink's source and
  docs included. You may not copy code. This note describes the facts in prose and in byte tables written for this note.
  It contains no code from any source and no pseudocode lifted from one. The only verbatim protocol constants are the
  8-byte XOR key and the 16-byte AES IV. Both are fixed protocol constants and are cited.
- **This ruling widens ADR 0012 section 5.1, (a) to (c), for the researcher** (which allowed only wire observations, Reolink
  material and owner captures, and forbade reading neolink). ADR 0012 records it as the #762 amendment.
- **No site data.** No byte, nonce, serial or capture from any camera appears here. Every example value in section 9
  is synthetic: it was computed for this note from made-up inputs.
- **Implementer rule (unchanged from ADR 0012):** build from this note. Do not open neolink, reolink_aio or
  `@hertzg/reolink-api` source. If this note is silent or ambiguous, ask the controller (`BLOCKED`). Do not go to the sources.

### Confidence scale

The sources are not fully independent of each other: reolink_aio's README says its Baichuan part "is based on the work
of" the neolink authors, and `@hertzg/reolink-api` says it mirrors reolink_aio. So no fact here is backed by two fully
independent sources. The labels mean:

| label | meaning |
|---|---|
| **2S** | Two separately maintained implementations, each used against real cameras, agree: neolink [NL-*] and reolink_aio [AIO]. They share lineage, so this is the strongest grade available, not strict independence. [HZ] agreeing is noted as corroboration only. |
| **1S** | One source only (named). |
| **INF** | Inferred by this note from the facts cited, not stated by any source. |

Source keys are defined in section 12. "NL-C" means neolink's Rust crate `crates/core`; the file is named each time.

---

## 1. Scope (what Wardenlens needs)

From ADR 0012 section 5.1 and ticket #316, the codec needs:

- frame header encode and decode: magic, field order, widths, endianness, body length, message id, class, the
  channel and message-number bytes, the status or encryption field, and the optional payload offset;
- body encryption: none, the fixed-key XOR ("BC encrypt"), and AES-128-CFB;
- the login handshake: nonce request, nonce reply, digest construction, login reply;
- XML body conventions;
- messages: **1** login, **31** event subscribe, **33** event push, **37** get service ports, **36** set service
  ports, plus keep-alive (**93**, section 7.6) and logout (**2**, section 7.7), which ADR 0012's subset does not list;
- unknown-id handling and the size limits seen in practice.

Sections 7.8 to 7.21 (#946) add the messages for cameras that turn: abilities, movement, lights, siren, talk, tracking.

Out of scope here: video and audio streams (message 3 and binary mode), UDP transport (battery cameras), the
device-to-device magic, and every message id that section 7 does not name.

---

## 2. Transport

| fact | confidence | citation |
|---|---|---|
| Plain TCP. The default port is 9000; the user can change it on the camera. Reolink calls it the "Media Port" or "Basic Service Port" and says it is on by default, for "all Reolink cameras except battery-powered cameras and the cameras in the NVR kits". | 2S + Reolink | [RL-1]; [AIO] `util.py` `DEFAULT_BC_PORT`; [TTF] |
| Reolink describes it only as its proprietary protocol. Reolink publishes no specification. | 1S (Reolink), weak: seen only as a search-result excerpt, the page itself could not be fetched | [RL-2] |
| The client opens the connection and sends first. The camera does not speak until it receives a request. | 2S | [NL-C] `bc_protocol/login.rs`; [AIO] `baichuan.py` `login` / `_get_nonce` |
| One TCP connection carries the whole session: login, the subscription and the pushes. | 2S | [NL-C] `bc_protocol/motion.rs`; [AIO] `subscribe_events` |
| A connection that carries nothing for a while may be dropped by the camera, so clients send a keep-alive (section 7.6). | 1S [HZ] ADR 0001 (states it); [AIO] (implies it by its keep-alive loop) | [HZ] `adr/0001-...md`; [AIO] `_keepalive_loop` |

---

## 3. Frame header

Every message is a header followed by `body_len` body bytes. **All multi-byte integers are little-endian** (2S:
[NL-C] `bc/de.rs` and `bc/ser.rs` read and write every field LE; [AIO] `base_protocol.py` uses `byteorder="little"`
throughout; [NL-D] reads with `le_uint`).

### 3.1 Layout

| offset | width | field | meaning | confidence |
|---|---|---|---|---|
| 0 | 4 | magic | the bytes `f0 de bc 0a` (that is, 0x0ABCDEF0 read as u32 LE) | 2S ([NL-C] `bc/model.rs`, [AIO] `util.py`, [NL-D], [TTF], [NL-P]) |
| 4 | 4 | msg_id | u32 LE, the message id (1 = login, 31, 33, ...) | 2S |
| 8 | 4 | body_len | u32 LE, the number of bytes after the header (extension plus payload). Does not include the header. | 2S ([NL-P] "Message length"; [NL-C] `bc/de.rs`; [AIO] `parse_bc_data`) |
| 12 | 1 | channel | u8. Also the **XOR offset** for BC encryption (section 5.2). Echoed in replies. | 2S ([NL-C] `bc/de.rs` passes `channel_id` as the XOR offset; [AIO] `_decrypt` reads byte 12 as `enc_offset = ch_id`; [NL-D] `enc_offset = buffer(12,1)`) |
| 13 | 1 | (see 3.3) | neolink: `stream_type` (0 = main/"clear", 1 = sub/"fluent", 4 = "balanced"; matters only for video). reolink_aio: the low byte of a 24-bit message number. | **sources disagree**, see 3.3 |
| 14 | 2 | (see 3.3) | neolink: u16 LE `msg_num`. reolink_aio: the upper two bytes of the 24-bit message number. | **sources disagree**, see 3.3 |
| 16 | 2 | status / encryption | **24-byte header:** u16 LE status code; 0 in requests, an HTTP-like code in replies (section 3.4). **20-byte header:** two bytes `LL dc` in the client's nonce request or `LL dd` in the camera's reply. `LL` is the encryption level (section 5.1). | 2S ([NL-C] `bc/model.rs`, `bc/codex.rs`; [AIO] `send`, `_decrypt`; [NL-P] "Encryption Flag" / "Status Code") |
| 18 | 2 | class | two bytes that pick the header length (3.2). This note gives the class as the **two bytes in wire order**, e.g. `14 64`. neolink names the same bytes as the u16 LE value 0x6414; reolink_aio and [HZ] name them "1464", read big-endian. The bytes on the wire are the same. | 2S |
| 20 | 4 | payload_offset | **24-byte classes only.** u32 LE, see 3.5. | 2S |

The header is 20 or 24 bytes. A frame of class `14 64` with an empty body is 24 bytes.

### 3.2 Classes and header length

| class bytes (wire order) | header length | where seen | confidence |
|---|---|---|---|
| `14 65` | 20 (no payload_offset; bytes 16..17 = encryption field) | "legacy" class: the client's nonce request (and the old full legacy login, which Wardenlens must not send, section 6.1) | 2S ([NL-C] `bc/model.rs` `has_payload_offset`; [AIO] `parse_bc_data`, `send`; [NL-D] `header_lengths`) |
| `14 66` | 20 (no payload_offset; bytes 16..17 = encryption field) | the camera's nonce reply | 2S |
| `14 64` | 24 | the client's modern requests; also some camera replies | 2S |
| `00 00` | 24 | most camera replies and pushes | 2S |
| `82 64` | 24 | "file download". This is the dissector's 0x6482 read LE, so the wire bytes are `82 64`. Not needed by Wardenlens. | 1S [NL-D] |
| anything else | unknown | neolink and the dissector fall back to 20 bytes; reolink_aio rejects the frame | **disagree**. Recommendation (INF): reject. The ticket requires rejecting malformed headers, and Wardenlens never needs any other class. |

### 3.3 Bytes 12..15: channel and message number (sources disagree)

- neolink: byte 12 is `channel_id` (0 for a single camera unless configured), byte 13 is `stream_type` (0 except for
  video), bytes 14..15 are a u16 LE message number that the client increments per request. ([NL-C] `bc/model.rs`
  `BcHeader`, `bc_protocol.rs` `new_message_num`; [NL-P] "The offset bytes are actually made up of ...")
- reolink_aio: byte 12 is a "ch_id": **250** for a device-level request, **251** for the event subscription
  (message 31), **channel + 1** (1..100) for a per-channel request, and **0 or 251** on pushes. Bytes 13..15 are a 24-bit LE
  message number that the client increments, modulo 2^24. ([AIO] `baichuan.py` `send`, comment "ch_id: 0/251 = push, 1-100 = channel,
  250 = host"; [HZ] `encoding/header.ts` repeats this.)
- **Agreed (2S):** the camera **echoes bytes 12..15** of a request in its reply, and the client matches a reply to its
  request on (msg_id, these four bytes). reolink_aio checks all four bytes ([AIO] `send` "message id error"); neolink
  matches on msg_id plus msg_num ([NL-C] `bc_protocol/connection/bcconn.rs` subscriptions).
- Both conventions work against real cameras in their user bases, so the camera evidently treats these bytes as opaque
  for the messages Wardenlens uses (INF).
- **Recommendation (INF):** the codec carries byte 12 as `channel: u8` and bytes 13..15 as opaque. Model them either as
  `(u8 stream, u16 num)` or as one 24-bit number, round-trip them unchanged, and let the session layer (#317) choose
  the values. Keep byte 13 at 0 and count in bytes 14..15 (neolink's layout), or use reolink_aio's 24-bit counter. Both
  are compatible with echo matching. Which channel value to send (0, or 250/251) is open question Q3.
- Byte 12 is also the XOR offset (5.2), so the channel value changes the XOR ciphertext. Vectors must cover offsets 0,
  250 and 251 at least.

### 3.4 Status codes (24-byte headers)

| value | meaning | confidence |
|---|---|---|
| 0 | in every request | 2S |
| 200 (`c8 00`) | OK | 2S |
| 201, 300 | treated as success by reolink_aio | 1S [AIO] `parse_bc_data`, [HZ] `client.ts` (corroboration) |
| 400 (`90 01`) | bad request or malformed packet; also seen as a **failed modern login** (a neolink test sample of a real failed login carries 400 with an empty body) and as a transient error on message 37, which neolink retries up to 5 times at 500 ms | 1S [NL-C] `bc/de.rs` test `test_bc_modern_login_failed`, `bc/model.rs` doc, `bc_protocol/services.rs` `get_services`; [NL-P] |
| 401 | unauthorized: wrong credentials at login | 1S [AIO] `login` / `parse_bc_data`; [HZ] `protocol/login.ts` (corroboration) |
| 406 | login refused because the device is set up as an "account device" | 1S [AIO] `login` comment |

Sources disagree on the failed-login code (400 in neolink's sample, 401 in reolink_aio). See Q4.

### 3.5 Body layout: extension and payload

The body of a 24-byte-header message has two parts, split by `payload_offset` (2S: [NL-M] intro, [NL-C] `bc/model.rs`
`ModernMsg` doc and `bc/de.rs` `bc_modern_msg`; [AIO] `send` sets `payload_offset = len(extension)`, `parse_bc_data`):

- bytes `[0, payload_offset)`: the **extension**, an XML document whose root is `<Extension version="1.1">`. It
  describes the payload (channel, binary mode and so on).
- bytes `[payload_offset, body_len)`: the **payload**, an XML document whose root is `<body>`, or binary data if
  the extension or an earlier extension on the same message number said `<binaryData>1</binaryData>`.
- `payload_offset == 0` means **no extension**: the whole body is the payload. A message with `body_len == 0` (a
  "header-only" message) has neither part. This is how many requests and acknowledgements look.
- 20-byte-header messages have no payload_offset. Their whole body is one document (2S).
- Every request of 7.1 to 7.7 has `payload_offset = 0`: no extension (2S, both send 31, 36, 37, 93 and the modern login
  without an extension). Camera replies to these were documented with payload_offset 0 ([NL-M] messages 1, 31, 33).
- **Validation (INF, security):** `payload_offset > body_len` is malformed: reject it. Neolink subtracts without a
  check, so do not rely on its behaviour as a guide.

### 3.6 The reversed magic

- Bytes `a0 cb ed 0f` (0x0FEDCBA0 read LE) are also accepted by neolink and reolink_aio. Both tie it to some
  snapshot (message 109) payload messages (2S: [NL-C] `bc/model.rs` `MAGIC_HEADER_REV` comment; [AIO] `util.py`
  `HEADER_MAGIC_REV` comment). [NL-P] says a reversed magic, which it gives as `a0 cd ed 0f` (it differs from the code by
  one byte, so probably a typo), is used "device <-> device, e.g. NVR <-> IPC".
- Wardenlens never requests message 109. **Recommendation (INF):** treat any other magic, the reversed one included,
  as a bad magic, as the ticket requires.

---

## 4. Message-number and binary mode notes (context only)

- A long message can be split across several frames with the same message number (video, talk, firmware upload)
  (1S [NL-C] `bc/model.rs` `BcMeta.msg_num` doc). Wardenlens's subset sends and receives only single-frame XML messages
  (INF from 7.x sizes).
- After an extension with `<binaryData>1</binaryData>`, later payloads on that message number are binary (2S: [NL-C]
  `bc/codex.rs`; [NL-P] "Starting Video"). Wardenlens never starts a stream. **Recommendation (INF):** a binaryData
  extension on any message is unexpected. Ignore and count it; never switch to binary mode.

---

## 5. Encryption

### 5.1 Negotiation (the encryption level byte `LL`)

- The client asks for a maximum level in the nonce request: bytes 16..17 = `LL dc` (2S).
- The camera answers in the nonce reply: bytes 16..17 = `LL dd`, the level it chose (2S).
- **What to request:** neolink and reolink_aio both send **`12 dc`** (level 0x12) (2S: [NL-C] `bc_protocol/login.rs`
  `MaxEncryption::Aes => 0xdc12`; [AIO] `send` `encrypt = "12dc"`; [HZ] `header.ts` example `0xdc12`). [NL-P] says the
  client sends `03 dc` for AES and that the camera replies with level 2 ("We are not sure why"). **Disagreement:** the
  older doc gives 0x03; both working implementations send 0x12. Recommendation: send `12 dc`.
- neolink's levels in requests: 0x00 none, 0x01 BC, 0x12 AES ([NL-C] `login.rs`). [NL-P] lists 0 unencrypted, 1 BC,
  2 AES (camera), 3 AES (client).
- **Levels in replies and what follows them:**

| reply `LL` | neolink | reolink_aio | recommendation (INF) |
|---|---|---|---|
| 0x00 | unencrypted afterwards | body read as plain text | no encryption for the session |
| 0x01 | BC (XOR) afterwards | XOR | XOR for every body of the session |
| 0x02 | AES afterwards | AES | AES after login (5.3) |
| 0x12 | "FullAes": AES, and media payloads are also encrypted | the nonce reply body is read as XOR; after login it uses AES | AES after login. The media part does not matter to Wardenlens. |
| 0x03 | **error** ("UnknownEncryption"), although a neolink test sample from a battery camera carries 0x03 and decodes its nonce body with XOR | treated like 0x02 (AES) | open question Q2: reject as `UnsupportedFirmware` until a capture shows the camera's behaviour |
| other | error | error | reject |

  Citations: [NL-C] `bc/codex.rs` (decoder sets the level from the 0xdd reply), `bc/crypto.rs` (`EncryptionProtocol`
  doc: "Camera/Firmwares before 2021 use BCEncrypt", "Latest cameras/firmwares use Aes"), `bc/de.rs` test `test_03_enc_login`;
  [AIO] `_decrypt`.
- reolink_aio does not track the negotiated level after login. It always sends AES and, on receive, falls back to XOR
  if AES output does not start with `<?xml` ([AIO] `send` default `enc_type=EncType.AES`, `_decrypt`). This is a sign
  that the cameras reolink_aio sees all negotiate AES (INF). **Recommendation:** decide the cipher from `LL` and do not
  guess by trial decryption. A body that does not decrypt to a well-formed bounded XML document is a parse error.

### 5.2 BC encryption: the fixed-key XOR

- **Key (protocol constant, 8 bytes):** `1f 2d 3c 4b 5a 69 78 ff`. Sources: [NL-C] `bc/crypto.rs` `XML_KEY`, [NL-P]
  "Encryption offset", [NL-D] `xml_decrypt`, [AIO] `util.py` `XML_KEY`. (2S)
- **Offset:** the header's byte 12 (the channel byte), a value 0..255. Despite [NL-P]'s wording ("encryption offset",
  shown as the 4-byte field), every implementation uses only byte 12 (2S: [NL-C] `bc/de.rs` and `bc/ser.rs` pass
  `channel_id`; [AIO] `_decrypt` and `send` (`enc_offset = ch_id`); [NL-D] `enc_offset = buffer(12,1)`; [HZ]
  `encoding/cipher.ts`). reolink_aio refuses to encrypt with an offset above 255.
- **Operation:** for the byte at index `i` of a segment (counted from 0 at the segment's first byte), the output byte
  is the input byte XOR `key[(offset + i) mod 8]` XOR `offset`. Encryption and decryption are the same operation. (2S;
  I checked my reading by reproducing [HZ]'s documented example values, section 9.)
- **Segments:** the extension and the payload are each encrypted separately, with the index restarting at 0 for each
  (2S: [NL-C] `bc/ser.rs` encrypts `bc_ext` and `bc_payload` separately, and `bc/de.rs` decrypts them separately; [AIO] `send`
  concatenates two separate XOR calls). This matters whenever the extension length is not a multiple of 8. Wardenlens
  sends no extensions, but a decoder must still handle them.
- Binary payloads are never XORed (1S [NL-C] `bc/ser.rs` `bc_payload`, `Binary` arm). Not relevant to Wardenlens.
- [TTF] calls the TCP routine `Nets_XmlEncryption`, a cut-down form of a UDP scrambler, and says it is not real
  encryption. It provides no confidentiality: anyone on the LAN can read XOR-protected traffic (INF).

### 5.3 AES encryption

| fact | confidence | citation |
|---|---|---|
| Cipher: **AES-128 in CFB mode with 128-bit feedback (CFB128)**. | 2S | [AIO] `_aes_encrypt` (`MODE_CFB`, `segment_size=128`); [NL-C] `bc/crypto.rs` (`cfb_mode` crate full-block CFB over `Aes128`); [NL-P] "AES cfb128"; [HZ] `cipher.ts` (corroboration, builds CFB128 from single-block AES) |
| **IV (protocol constant):** the 16 ASCII bytes `0123456789abcdef` (hex `30 31 32 33 34 35 36 37 38 39 61 62 63 64 65 66`). | 2S | [NL-C] `bc/crypto.rs` `IV`; [AIO] `util.py` `AES_IV`; [NL-P]; [NL-D] `aes_decrypt` |
| **Key derivation:** form the string `nonce + "-" + password` (the nonce exactly as received, an ASCII hyphen, then the plain-text password, UTF-8). Take its MD5. Write the digest as **upper-case** hexadecimal. The key is the **first 16 hex characters, taken as 16 ASCII bytes**. The hex string itself is the key material; it is not decoded back to 8 binary bytes. | 2S | [NL-C] `bc_protocol/credentials.rs` `make_aeskey`; [AIO] `_get_nonce` (`md5_str_modern(f"{nonce}-{password}")[0:16]`, then `encode("utf8")`); [NL-P] "AES Encryption"; [NL-D] `aes_decrypt`; [HZ] `login.ts` |
| An absent password is used as the empty string (key from `nonce + "-"`). | 1S | [NL-C] `credentials.rs` (`unwrap_or_default`) |
| **Fresh IV per segment:** every encrypted segment (each extension, each XML payload) starts a new CFB stream from the fixed IV. No cipher state carries over between segments or messages. | 2S | [AIO] creates a new cipher object from `AES_IV` on every `_aes_encrypt` / `_aes_decrypt` call, and `send` encrypts extension and body separately; [NL-C] `bc/crypto.rs` clones the freshly initialised cipher on every call; [NL-D] sets the IV on every packet; [HZ] `cipher.ts` says "each starting from the IV" |
| No padding: CFB keeps the plaintext length, so the ciphertext length equals the plaintext length. | 2S | follows from CFB; [AIO], [HZ] |
| **When AES applies:** to every non-empty XML segment, in both directions, **after a successful login**, when `LL` was 0x02 or 0x12. | 2S | [NL-C] `bc/codex.rs`, `bc/de.rs`; [AIO] `send` default |
| **Login messages (msg_id 1) are never AES**, even when AES was negotiated: the modern login request and its reply use XOR (or none if `LL` = 0). | 2S | [NL-C] `bc/codex.rs` encoder caps msg_id 1 at BC, and `bc/de.rs` caps it on decode; [AIO] `login` sends with `EncType.BC`; [HZ] `login.ts` "both XOR-encrypted" |
| Header-only messages carry no ciphertext. | 2S | trivially; [AIO] `send` encrypts only when `mess_len > 0` |

Security consequences (INF), already accepted as residuals in ADR 0012 crypto items 24 and 25:

- The fixed IV with CFB means equal plaintext prefixes give equal ciphertext prefixes within a session. Every XML body
  starts with the same declaration, so its first bytes are known plaintext.
- The key depends only on the nonce and the password. Anyone who knows the password and sees the nonce (sent XOR-protected
  in the clear) can decrypt the session.
- ADR 0012 crypto item 30 ("`getrandom::fill` client nonce, 16 bytes" for `baichuan`) has **no counterpart in the
  protocol**. No source has a client nonce in Baichuan login. The item should be dropped or explained when ADR 0012 is
  amended.

---

## 6. Login handshake

### 6.1 Sequence

1. **Nonce request (client).** A 20-byte header: magic, msg_id 1, body_len 0, byte 12 = channel, bytes 13..15 =
   message number, bytes 16..17 = `12 dc`, class `14 65`. **No body.** (2S: [NL-C] `bc_protocol/login.rs` sends
   `LegacyMsg::LoginUpgrade`, which [NL-C] `bc/ser.rs` serialises as header-only; [AIO] `_get_nonce` sends msg 1, class
   1465, no body, comment "send only a header to receive the nonce"; [HZ] `login.ts`.)
   - **Do not send the old "legacy login"**: [NL-P] and [NL-M] document a 1836-byte body holding the MD5 of the user name
     and the MD5 of the password (31 upper-case hex characters plus NUL each, then zero padding). That leaks an unsalted
     MD5 of the password. Both working implementations get the nonce without it, and neolink's own code has it
     commented out. (2S for "not needed".)
2. **Nonce reply (camera).** A 20-byte header, class `14 66`, bytes 16..17 = `LL dd`. The body is XOR-encrypted with the
   offset from its byte 12 when `LL` ≠ 0, or plain when `LL` = 0 (2S: [NL-C] `bc/de.rs` "During login, the max encryption
   is BcEncrypt since the nonce has not been exchanged yet"; [AIO] `_decrypt` with its XOR fallback). The decrypted body:

   ```
   <?xml version="1.0" encoding="UTF-8" ?>
   <body>
   <Encryption version="1.1">
   <type>md5</type>
   <nonce>…</nonce>
   </Encryption>
   </body>
   ```

   (element names: 2S, [NL-M] message 1; [NL-C] `bc/xml.rs` `Encryption`; [AIO] reads `nonce` from the reply). `type` has
   only been seen as `md5` (1S [NL-C] `bc/xml.rs` doc). **Nonce format:** treat it as an opaque string. Seen: 16
   upper-case hex characters ([NL-M] example; [NL-C] `bc/de.rs` test) and a 22-character mixed-case form beginning
   `0-` from a battery camera ([NL-C] `bc/de.rs` test `test_03_enc_login`). Recommendation (INF): accept 1..64 bytes of
   printable ASCII other than `<`, `>`, `&`, and refuse anything else before it reaches a hash.
   - A **legacy-only** camera answers the nonce request with status `c8 00`, class `00 00` and a device description, not an
     Encryption element (1S [NL-M] message 1 notes). Recommendation: `UnsupportedFirmware`.
3. **Modern login (client).** A 24-byte header: msg_id 1, class `14 64`, status 0, payload_offset 0, the same channel
   byte, a message number (neolink reuses the nonce request's number; reolink_aio takes a new one; both work, 2S). The
   body is XOR-encrypted (or plain if `LL` = 0), never AES (5.3):

   ```
   <?xml version="1.0" encoding="UTF-8" ?>
   <body>
   <LoginUser version="1.1">
   <userName>{user digest}</userName>
   <password>{password digest}</password>
   <userVer>1</userVer>
   </LoginUser>
   <LoginNet version="1.1">
   <type>LAN</type>
   <udpPort>0</udpPort>
   </LoginNet>
   </body>
   ```

   (2S: [NL-M] message 1 modern; [NL-C] `bc/xml.rs` `LoginUser`, `LoginNet` and its default; [AIO] `xmls.py` `LOGIN_XML`.)
   `LoginNet/type` is `LAN` "even on wifi" and `udpPort` is 0 over TCP (1S [NL-C] `bc/xml.rs` doc).
4. **Login reply (camera).** A 24-byte header, msg_id 1, class seen as `00 00`, payload_offset 0, status 200 on success.
   Its body is XOR-encrypted XML with `<DeviceInfo>` (and often `<StreamInfoList>`) (2S: [NL-M]; [NL-C] `bc/de.rs`
   test `test_bc_modern_login_success`; [AIO] `login` parses `DeviceInfo`). On failure: a non-200 status and an empty
   body (400 in neolink's sample, 401 or 406 in reolink_aio; see 3.4 and Q4).
5. After a 200 login reply, if `LL` was 0x02 or 0x12, every later message in both directions uses AES (5.3).

### 6.2 Digest construction

- **User digest** = MD5 of (user name followed directly by the nonce, no separator, UTF-8), written as upper-case hex,
  **truncated to the first 31 characters** (the 32nd hex digit is dropped). (2S: [NL-C] `bc_protocol/login.rs` and
  `bc_protocol.rs` `md5_string` with `Truncate`; [AIO] `util.py` `md5_str_modern` (`[0:31]` then upper case) and `login`;
  [HZ] `login.ts` `md5Modern`.)
- **Password digest** = the same construction over (password followed directly by the nonce).
- The truncation to 31 characters is deliberate. neolink's comment ties it to a 32-byte firmware buffer with a NUL
  terminator, so only 31 characters are compared (1S [NL-C] `login.rs` comment; [NL-P] "Bytes 32 is always zero").
- Upper-case versus lower-case: 2S upper. Hex of the full 16-byte digest, then cut: 2S.
- Security (INF): an observer of one login gets `MD5(password || nonce)` for a known nonce, which permits an offline
  dictionary attack. This is ADR 0012 crypto item 24. Wardenlens wipes the password buffer after computing both the
  digest and the AES key. The AES key also derives from the password, so the key is secret material too: redact it in
  `Debug` (SEC-6).

---

## 7. Messages used by Wardenlens

All requests of 7.1 to 7.7 use a 24-byte header with class `14 64`, status 0, payload_offset 0 and no extension (2S unless noted).

### 7.1 Message 1: login
See section 6.

### 7.2 Message 31: subscribe to alarm events

| fact | confidence | citation |
|---|---|---|
| Request: header-only (body_len 0). | 2S | [NL-C] `bc_protocol/motion.rs` `start_motion_query`; [AIO] `subscribe_events` (`send(cmd_id=31, ch_id=251)`, no body); [NL-M] message 31 |
| Reply: status 200, header-only. Anything other than 200 means the subscription failed. | 2S | [NL-C] `motion.rs`; [NL-M] message 31; [HZ] `header.ts` example of a 31 reply (corroboration) |
| "Some cameras will not send message 33 to the client until after this msg has been received." Other cameras may push without it, so send it once after login. | 1S | [NL-M] message 31 notes |
| reolink_aio sends it with byte 12 = 251. neolink sends it with its configured channel (default 0). | 2S (each its own) | [AIO] `send(cmd_id=31, ch_id=251)`; [NL-C] `motion.rs` |
| reolink_aio repeats message 31 as its keep-alive **until the first push has arrived**, then switches to message 93. It re-sends 31 after every reconnect. | 1S | [AIO] `_keepalive_loop`, `_reestablish_connection`; [HZ] ADR 0001 mirrors it |
| No unsubscribe message is used by either implementation. They log out or close instead. | 2S | [AIO] `unsubscribe_events`; [NL-C] (none in `motion.rs`) |

### 7.3 Message 33: alarm event push (camera to client, unsolicited)

- Header: msg_id 33, class seen as `00 00`, status 200, payload_offset 0. The body is the payload XML, encrypted with
  the session cipher (2S: [NL-M] message 33; [AIO] push path `_push_callback` → `_decrypt`).
- It is not a reply. It does not echo any request's message number. Route it by msg_id (2S: [NL-C] `motion.rs`
  `subscribe_to_id(MSG_ID_MOTION)`; [AIO] unrequested messages go to `_push_callback`). Byte 12 on pushes is 0 or 251
  (1S [AIO] comment).
- Body (element names 2S: [NL-M], [NL-C] `bc/xml.rs` `AlarmEventList`/`AlarmEvent`, [AIO] `_parse_xml` cmd 33):

  ```
  <?xml version="1.0" encoding="UTF-8" ?>
  <body>
  <AlarmEventList version="1.1">
  <AlarmEvent version="1.1">
  <channelId>0</channelId>
  <status>MD</status>
  <AItype>none</AItype>
  <recording>0</recording>
  <timeStamp>0</timeStamp>
  </AlarmEvent>
  </AlarmEventList>
  </body>
  ```

| element | meaning | confidence |
|---|---|---|
| `AlarmEventList` | the container. It can hold several `AlarmEvent` elements, one per channel. | 2S ([NL-C] `bc/xml.rs` doc "Camera can send multiple per message"; [AIO] loops over children) |
| `AlarmEvent/channelId` | 0-based channel; 0 on a single camera | 2S |
| `AlarmEvent/subChannel` | optional sub-channel (multi-lens devices) | 1S [AIO] `_get_sub_channel_from_xml_element`, `xmls.py` `SUB_CHANNEL_EXTENSION_XML` |
| `AlarmEvent/status` | **comma-separated** alarm kinds, or `none` when idle. `MD` = motion. Others seen: `visitor` (doorbell), `tamper` [AIO]; `videoLoss`, `blind`, `IOAlarm` [HZ, which claims a firmware reading]. neolink knows only `MD` and `none`. | `MD`/`none`: 2S. The comma list and other values: 1S [AIO] (substring tests), [HZ] `params/alarm-event-list.ts` |
| `AlarmEvent/AItype` | optional. A comma-separated list of AI detections, or `none`. Values seen: `people`, `vehicle`, `dog_cat`, `face`, `other`. reolink_aio warns on unknown values and treats `other` as motion when `status` has no `MD`. | present and optional: 2S ([NL-C] `Option`, [AIO]). Values: `people`/`none` 2S; `vehicle`, `dog_cat`: 1S [AIO] `AI_DETECTS`; `face`, `other`: 1S [HZ]/[AIO] |
| `AlarmEvent/recording` | 0 or 1 | 2S ([NL-C], [HZ]) |
| `AlarmEvent/timeStamp` | integer, 0 when not recording or idle. Its epoch and unit are not established. | element 2S; semantics open (Q6) |
| `AlarmEvent/smartAiTypeList/...` | optional nested "smart" detection zones (crossline, intrusion and so on) | 1S [AIO]. Wardenlens: parse-and-ignore within the limits |
| other children of `AlarmEventList`, e.g. `DayNightEvent` (with `mode`) | other event kinds in the same message | 1S [AIO] (warns on unknown tags) |

- neolink treats an `AlarmEvent` for its channel as "motion start" when `status` ≠ `none` or `AItype` ≠ `none`, and as
  "stop" otherwise (1S [NL-C] `motion.rs`). reolink_aio sets motion = "`MD` is among the `status` values", and also when
  `AItype` contains `other` (1S [AIO]).
- **Recommendation for the ticket's parser (INF):** split `status` and `AItype` on commas and trim spaces. Map `MD` to
  motion, `none` to an empty set, and keep every other token as a counted `Other(String)` (bounded by the text limit).
  Look up child elements by name and accept any order. Ignore unknown children and count them. Ignore a missing `AItype`.
- Whether the camera pushes the current state right after message 31 is not established (Q5). ADR 0012 already
  re-emits the level on the first push after `Connected`.

### 7.4 Message 37: get service ports

| fact | confidence | citation |
|---|---|---|
| Request: header-only. | 2S | [NL-C] `bc_protocol/services.rs` `get_services`; [AIO] `get_ports` (`send(cmd_id=37)`) |
| Reply: status 200, payload XML (session cipher). The camera may answer **400 transiently**; neolink retries up to 5 times, 500 ms apart. | 2S for the reply; 1S for the 400 retry ([NL-C]) | |
| The reply's `<body>` holds one element per service. Each element carries `version="1.1"` and has a port child and an optional `enable` child: | 2S for the element set | [NL-C] `bc/xml.rs` `ServerPort` … `OnvifPort` and `services.rs` getters; [AIO] `get_ports` iterates every child generically |

| element | port child | `enable` | notes |
|---|---|---|---|
| `ServerPort` | `serverPort` | optional, `1`/`0` | the Baichuan port itself, default 9000 ([NL-C] doc). **Wardenlens never writes it** (ADR 0012) |
| `HttpPort` | `httpPort` | optional | default 80 ([NL-C] doc) |
| `HttpsPort` | `httpsPort` | optional | default 443 |
| `RtspPort` | `rtspPort` | optional | default 554 |
| `RtmpPort` | `rtmpPort` | optional; "can be None on cameras that can't change it" ([NL-C] doc) | default 1935 |
| `OnvifPort` | `onvifPort` | optional | default 8000 |

- reolink_aio derives keys generically. It takes the element name minus `Port`, lower-cased, and strips that prefix
  from each child name, so it tolerates elements it does not know (1S [AIO] `get_ports`). Whether real replies hold
  elements beyond these six is **not established** (Q7). ADR 0012's rule ("an element the parser does not model fails
  the read with `UnsupportedFirmware`") is therefore a real risk on some models. It is a design choice, not a protocol fact.
- reolink_aio follows the camera when `serverPort` differs from the port it is connected to (1S [AIO]).

### 7.5 Message 36: set service ports

| fact | confidence | citation |
|---|---|---|
| Request: a payload XML `<body>` holding the element(s) to change, same names as in 37. | 2S | [NL-C] `services.rs` `set_services` and `set_http` and the others; [AIO] `set_port_enabled` |
| neolink sends **one element**: it reads the current element with 37, changes `port` and/or `enable`, and sends that whole element back (port child plus `enable`). reolink_aio sends one element with **only** `<enable>1</enable>` or `<enable>0</enable>` and no port child. Both are accepted by real cameras. | 2S (each its own) | as above |
| Reply: status 200, header-only. **Some cameras send no reply on success**: neolink waits 500 ms and then assumes success. reolink_aio waits for a reply with its normal timeout. | 1S for "no reply" ([NL-C] `set_services` comment) | |
| A non-200 reply is a failure. | 2S | |

- Recommendation (INF), matching ADR 0012 section 9: write back the element exactly as read with 37, only `enable`
  changed (neolink's form). It keeps the port value explicit. Treat "no reply within the operation deadline" as
  **unknown** and verify with a fresh 37, never as success. This is the drift check of ADR 0012 section 9.3.

### 7.6 Keep-alive: message 93 (`LinkType`)

| fact | confidence | citation |
|---|---|---|
| Both implementations use **message 93** as the keep-alive or ping: a header-only request answered with status 200. neolink calls it "ping"; reolink_aio calls it "LinkType is used as keepalive". | 2S | [NL-C] `bc/model.rs` `MSG_ID_PING = 93`, `bc_protocol/ping.rs`; [AIO] `_keepalive_loop`; [NL-M] message 93 (header-only request) |
| The reply body, if any, is `<body><LinkType><type>LAN</type></LinkType></body>`. | 1S | [NL-C] `bc/xml.rs` `LinkType`; [NL-M] lists 93 as `<LinkType>` |
| reolink_aio sends it after 30 s with no received data (adaptive, starting from at least 9 s). [HZ] defaults to 30 s. | 1S (+[HZ]) | [AIO] `KEEP_ALLIVE_INTERVAL = 30`, `MIN_KEEP_ALLIVE_INTERVAL = 9` |
| Message 234 ("UDP keep alive") is a camera-initiated heartbeat answered by the client. Both sources tie it to UDP connections. Not needed over TCP. | 2S for "UDP"; INF for "not over TCP" | [NL-C] `bc/model.rs`, `bc_protocol/keepalive.rs`; [AIO] `_push_callback` "UDP heartbeat" |

- ADR 0012 plans a 60 s liveness read with message 37 and says "nothing else is sent". The sources keep a session
  alive at 30 s or less with message 93. Whether the camera drops an idle session before 60 s is open (Q8). ADR 0012
  should allow message 93 and say which message keeps the session alive.

### 7.7 Message 2: logout

- reolink_aio sends msg_id 2 with the payload `<body><LoginUser version="1.1"><userVer>1</userVer></LoginUser></body>`
  (session cipher) and then closes the socket. It tolerates the connection closing before a reply (1S [AIO] `xmls.py`
  `LOGOUT_XML`, `_logout_no_mutex`).
- neolink and [NL-M] send `LoginUser` holding the **plain-text user name and password** (1S [NL-C] `bc_protocol/logout.rs`;
  [NL-M] message 2). **Wardenlens must never do this.**
- Recommendation (INF): logout is optional. Either send reolink_aio's credential-free form or just close the TCP
  connection. ADR 0012's subset does not list message 2, so closing the socket is the default unless the subset is amended.

### 7.8 PTZ and camera features: common rules (#946)

Sections 7.8 to 7.20 describe what the protocol offers for a camera that turns. They are not part of the subset
ADR 0012 5.1 allows today; an ADR amendment decides which of them Wardenlens sends.

| fact | confidence | citation |
|---|---|---|
| Every request below uses a 24-byte header, class `14 64`, status 0, and the session cipher (5.3). | 2S | [NL-X] each `bc_protocol/*.rs`; [AIO2] `send` |
| A per-channel request carries an **extension** `<Extension version="1.1"><channelId>N</channelId></Extension>`, so `payload_offset` is the length of the extension and is not 0. The extension and the payload are encrypted as two segments (5.2, 5.3). | 2S | as above |
| The `channelId` is 0-based, 0 on a single camera. It is repeated inside most payloads. | 2S | as above |
| A camera with two lenses may have sub-channels: the extension then also carries `<subChannel>M</subChannel>`. | 1S | [AIO2] `xmls.py`, `get_abilities` |
| Captures of messages 18 and 19 in [NL-M] show `payload_offset` 0, so at least one camera accepted them without an extension. | 1S | [NL-M] 18, 19 |
| A read is answered with status 200 and a payload. A write is answered with status 200 and no body. | 2S | [NL-X]; [NL-M]; [AIO2] |
| Some cameras do not answer a successful write of message 209 (neolink waits 500 ms, then assumes success). Treat no answer as **unknown** and read back, as in 7.5. | 1S; advice INF | [NL-X] `ledstate.rs` |
| Status 400 is what an unsupported or malformed request gets; reolink_aio retries it after 1.5 s (a sleeping battery camera also answers so) and takes it as "not supported" for message 58. Status 422 is specific to talk (7.17). No other refusal code is documented, so the code for "this user may not" is not known (Q13). | 1S | [AIO2] `send`, `GetUser`; [NL-X] `talk.rs` |
| A settings write is read, change, write back: the whole document is read, one element is changed, and the document is sent back. An element the camera did not send is never added. | 2S | [AIO2] `SetAiCfg`, `set_status_led`, `set_floodlight`; [NL-X] `ledstate.rs` |

**Login level.** A Reolink account is an administrator (`userLevel` 1) or a user (`userLevel` 0) (2S: [NL-X] `xml.rs` `User`;
[AIO2] `GetUser`). What the account may do is reported by message 151 (7.9). Reolink's own pages disagree about what a plain user may
do: one says such an account can "view and operate" but set no parameters [RL-4], and a staff answer says common users cannot control
PTZ [RL-5] (each 1S, seen only as a search excerpt). Home Assistant requires an administrator account [HA-D]. So read message 151
and do not assume.

### 7.9 Abilities: messages 199 and 151

**Message 199, `Support`: what the camera has.** Client to camera, header-only, no extension. The answer is `<Support>` with elements for
the whole device and one `<item>` per channel, keyed by `chnID`; `<subItem>` elements describe sub-channels (2S for the message and `item`:
[NL-X] `support.rs`, `xml.rs`; [AIO2] `get_abilities`. `subItem`: 1S [AIO2]). All values are integers; an absent element means
"not supported" (1S [AIO2] `api_version`). Several are bit fields. The bit meanings are 1S [AIO2] `get_host_data`, `get_channel_data`.

| element | where | meaning |
|---|---|---|
| `ptzType` | item | 0 none. Zoom for 1, 2, 5. Pan for 2, 3, 5, 6, 7. Tilt for 2, 3, 5, 6. The HTTP API uses the same field name and labels 1 to 5 (`reolink-http.md` 3.2) |
| `ptzControl` | item | bit 1 set: **no** diagonal moves. Bit 2: guard. Bit 3: calibration. Bit 4: digital zoom. Bit 6: speed can be chosen |
| `ptzPreset`, `ptzPatrol` | item | above 0: saved positions, patrol. reolink_aio ignores `ptzPatrol` and reads the list (7.13) instead |
| `autoPt` | item | above 0: the `Auto` (continuous turning) command |
| `supportPtz3DLocation` | item | above 0: point and zoom to a rectangle (7.11) |
| `autoFocus` | item | autofocus; the meaning of its values is not established |
| `aitype` | item | bit 1 people, 2 vehicle, 3 face, 4 dog or cat, 6 other (PIR), **7 tracking**, 8 delay, 9 sensitivity, **13 tracking limits**, 17 package, 22 crying, 23 the newer detector (7.18), 25 tamper |
| `ledCtrl` | item | bit 0 status light; bits 1 and 2 together: white light; bit 12 infrared brightness; bit 17 colour temperature; bit 19 light on events |
| `audioVersion` | item | bit 2: siren can be sounded; bits 4, 5, 9: volume settings |
| `ipcAudioTalk` (item), `audioTalk` (device) | | above 0: ask message 10 (7.17) |
| `newIspCfg` | item | bit 0: day and night mode |
| `rtsp`, `onvif`, `rtmp` | device | above 0: the service exists. It does **not** say that it is switched on; message 37 does |
| `netPort` | device | the low 6 bits at 0 or 1: the camera has no HTTP API |

**Message 151, `AbilityInfo`: what this account may do.** The request has no payload; the extension carries `userName` (the plain user name)
and `token`, a comma-separated list of groups: `system`, `streaming`, `PTZ`, `IO`, `security`, `replay`, `disk`, `network`, `alarm`, `record`,
`video`, `image` (2S: [NL-X] `abilityinfo.rs`; [AIO2] sends `image, video`). The answer has one element per group with `subModule` children,
each with an optional `channelId` and an `abilityValue`, a comma-separated list of names ending in `_rw` or `_ro` (2S).

| ability | group | covers | confidence |
|---|---|---|---|
| `control` | `PTZ` | messages 18, 19, 190, 294, 295. neolink demands `rw` for all but the 294 read | 1S [NL-X] `ptz.rs`; the group is INF from its name |
| `ledState` | `image` | 208, 209 | 2S |
| `port` | `network` | 37, 36 | INF from the name; listed in [NL-M] 151 |
| not known | | guard, patrol, tracking, white light, siren, talk | Q13 |

**Do not send message 58.** It returns the user list, and the public example shows a `password` element for each user (1S [NL-M] 58).
Message 151 answers the question without that.

### 7.10 Move and stop: message 18, `PtzControl`

Payload: `<PtzControl version="1.1">` with `channelId`, optional `speed`, `command`, and for a patrol `patrolId`.

| fact | confidence | citation |
|---|---|---|
| Commands `left`, `right`, `up`, `down`, `leftUp`, `leftDown`, `rightUp`, `rightDown`, `stop`. | 2S for the set | [NL-X] `xml.rs`; [NL-M] 18; [AIO2] `PtzEnum` |
| **The sources disagree on case.** neolink sends `left`, `stop`; reolink_aio passes the HTTP names through unchanged: `Left`, `Stop`. Both are used on real cameras, so the camera probably ignores case (INF). Q12. | each 1S | [NL-X] `ptz.rs`; [AIO2] `set_ptz_command` |
| Also `ZoomInc`, `ZoomDec`, `Auto`, `StartPatrol`, `StopPatrol`. | 1S | [AIO2] `PtzEnum`, `ctrl_ptz_patrol` |
| `FocusInc`, `FocusDec` exist in the HTTP API. Whether message 18 takes them is not known. Use 7.11 for focus. | INF | `reolink-http.md` 4.1 |
| One note says the diagonals "do not seem to work"; `ptzControl` bit 1 tells which cameras lack them. | 1S each | [NL-M] 18; [AIO2] |
| `speed`: neolink always sends it, default 32, and 0 with `stop`. reolink_aio leaves it out unless the camera reports that speed can be chosen. Home Assistant offers 1 to 64. | 1S each | [NL-X] `ptz.rs`, `src/ptz/mod.rs`; [AIO2]; [HA-C] `services.yaml` |
| **A move has no end of its own.** The camera turns until it gets `stop` or reaches its mechanical limit. | 2S | [HA-D]; [NL-X] `src/ptz/mod.rs` (moves, waits, then sends stop) |
| There is no time-out field in the message. | 2S (neither source has one) | [NL-X]; [AIO2] |

**If the connection drops while the camera moves.** No source says that the camera stops. The message has no time-out, so assume that
it **keeps turning to its limit** (INF, Q14). A driver therefore needs (INF):

1. a deadline of its own for every move, after which it sends `stop` whatever the browser does;
2. `stop` as the first request after a reconnect, if a move was open when the session was lost;
3. `stop` sent ahead of anything queued, and repeated if its answer does not come;
4. no automatic resend of a move. A resend of `stop` is harmless.

**Is it moving, and where is it pointing?**

| message | direction | content | confidence |
|---|---|---|---|
| 542 | pushed | `channelId`, `ptzRunning` 1 or 0 | 1S [AIO2] |
| 723 | pushed when a move has ended | `coordinatePoint` with `channel` or `channelId`. reolink_aio only takes it as a hint to read 433 | 1S [AIO2] |
| 433 | read, channel extension | `pPos` and `tPos`, integers. Unit, zero and direction are not documented (Q15) | 1S [AIO2] |
| 341 | write, channel extension, no payload | starts the calibration: the camera runs to its limits | 1S [AIO2] |

### 7.11 Zoom and focus: messages 294, 295, 224, 225, 445

| message | body | confidence |
|---|---|---|
| 294 read, channel extension | answer `PtzZoomFocus`: `channelId`, `zoom` and `focus`, each with `minPos`, `maxPos`, `curPos` (integers) | 2S |
| 295 write | `StartZoomFocus`: `channelId`, `command`, `movePos` (an absolute position inside the range of 294) | 2S |
| 224 read, 225 write | `AutoFocus`: `channelId`, `disable` (1 = autofocus off) | 1S [AIO2] |
| 445 write | `Ptz3DLocation`: `channelId`, `posX`, `posY` (centre of the rectangle), `posWidth`, `posHeight`, `speed` (1 to 64, default 20), `width`, `height` (the picture these pixels refer to) | 1S [AIO2] |

- `command` for zoom is `zoomPos` in neolink and `ZoomPos` in reolink_aio; for focus `FocusPos` [AIO2]. Same question of case: Q12.
- The range differs per camera: one example has zoom 1000 to 6000 and focus 1 to 100 (1S [NL-M] 294), and older HTTP comments have 0 to 33
  and 0 to 223 (1S [AIO2] `api.py`). Always take it from 294. neolink reads 1000 as 1x, "not sure" (1S).
- A move to a position ends by itself, so 295 is the safer way to zoom: no stop is needed (INF).
- While the camera zooms, 542 is pushed too; reolink_aio reads 294 again on each (1S).

### 7.12 Saved positions: messages 190 and 19

| message | body | confidence |
|---|---|---|
| 190 read, channel extension | answer `PtzPreset`: `channelId`, `presetList` with `preset` elements: `id`, `name` | 2S |
| 19 go to | `PtzPreset`: `channelId`, `presetList/preset` with `id` and `command` = `toPos` | 2S |
| 19 save the current position | the same with `command` = `setPos` and `name` | 1S [NL-X] `ptz.rs`, [NL-M] 19 |

- Ids: [NL-M] shows id 0; the HTTP guide says 1 to 64 (`reolink-http.md` 4.3). Use the ids that 190 returns; which id a new position
  may take is Q16.
- No source deletes a position over this protocol. HTTP can (`enable` 0).
- The list may hold only the positions in use: reolink_aio takes every entry with an id and a name as valid (1S).

### 7.13 Patrol: message 64

Read with a channel extension. The answer has `cruiseList` with `cruise` elements: `id`, `name`, `enable` (1 = set up), `cruising` (1 = running)
(1S [AIO2] `get_ptz_patrol`). Start and stop are message 18 with `StartPatrol` or `StopPatrol` and `patrolId` (1S [AIO2]). Changing a patrol over
this protocol is not documented. Whether a `stop` ends a patrol is not known, so send `StopPatrol` (INF). A patrol runs on
when the client leaves: it is the camera's own function (INF).

### 7.14 Home position ("guard"): messages 332 and 331

The guard is one saved position to which the camera returns by itself after a time without movement or detection (1S [HA-D]).

| message | body | confidence |
|---|---|---|
| 332 read, channel extension | `benable` (return by itself, 1 or 0), `bvalid` (1 = a guard position exists), `timeout` (seconds) | 1S [AIO2] |
| 331 write | `PtzGuard`: `channelId`, `benable`, `command` (`setGrd` to change the setting, `toGrd` to go there now), `timeout`, `needSetPos` (1 = save the present position as guard), `imageName` (empty) | 1S [AIO2] |

- `timeout`: Home Assistant offers 10 to 300 s (1S [HA-C] `number.py`); Reolink's HTTP guide says only 60 works ([RG8] 3.7.15, 2023). Q17.
- Send `needSetPos` 0 for everything except "save this position", or the guard is silently moved (INF).
- A guard with `benable` 1 also brings a camera back that was left turned away after a lost connection. It does not stop the movement (INF).

### 7.15 Tracking: messages 299, 300, 434, 435

`AiCfg` is read with 299 (channel extension) and the whole document is written back with 300 (read 2S: [NL-M] 299, [AIO2]; write 1S [AIO2]).

| element | meaning | confidence |
|---|---|---|
| `smartTrack` | tracking on, 1 or 0 | 2S |
| `smartTrackMode` | 2 digital, 3 digital first, 4 pan and tilt first (1 is probably pan and tilt only) | 1S [AIO2] `TrackMethodEnum` |
| `smartTrackModeAbility` | bit field. Offer a choice only when more than one bit is set. The example is 14; that bit n stands for mode n+1 is a guess | 1S; the mapping INF |
| `smartTrackObjectStopDelay`, `smartTrackObjectDisappearDelay` | seconds until the camera turns back after the object stopped or was lost | 2S for the names, 1S for the meaning [HA-D] |
| `smartTrackType` | what is followed, e.g. `people` | 1S [NL-M] |
| `detectType` | what is detected, comma-separated | 1S [NL-M] |
| `smartTrackPt` | not explained | 1S [NL-M] |

Limits: 434 reads and 435 writes `leftLimit` and `rightLimit`; -1 means none (1S [AIO2]). The upper end is 2700 in reolink_aio and 6000 in Home
Assistant, so the sources disagree: Q15. Tracking turns the camera without any client; it may work against a user who
steers by hand. What wins is not documented: Q18.

### 7.16 Lights, infrared and siren

**Infrared and status light: 208 read, 209 write, `LedState`** (2S: [NL-X] `ledstate.rs`, [NL-M]; [AIO2]).

| element | values |
|---|---|
| `state` | infrared: `auto`, `close` (off), `open` (on). `open` is 1S [NL-X] |
| `lightState` | status light: `open`, `close` |
| `IRLedBrightness` | optional, if `ledCtrl` bit 12; the range is not documented (1S [AIO2]) |
| `ledVersion` | only in the answer. neolink removes it before writing, reolink_aio sends it back |

**White light.**

| message | body | confidence |
|---|---|---|
| 288 write | `FloodlightManual`: `channelId`, `status` 1 or 0, `duration` in seconds (both sources use 180). The light goes out by itself after it (INF from the name) | 2S |
| 291 pushed | `FloodlightStatusList/FloodlightStatus`: `channel`, `status` | 2S |
| 289 read (reolink_aio), 438 read (neolink) | `FloodlightTask`, see below. **The sources use different ids**; reolink_aio parses both the same way | 1S each |
| 290 write | `FloodlightTask`, written back | 2S |

`FloodlightTask`: `brightness_cur`, with `brightness_min` and `brightness_max` in the answer; `alarmMode` and `enable` (the mode, written to both);
`duration` (seconds on after an event); a schedule (`startHour`, `startMin`, `endHour`, `endMin`) (2S for the names). Modes: 0 off, 1 automatic, 2 on at
night, 3 schedule, 4 schedule plus, 5 automatic adaptive, 6 adaptive, 7 automatic with PIR. Values from 4 up differ from the HTTP numbers (1S [AIO2]).

**Siren: 263 write, `audioPlayInfo`** (2S for the message: [NL-X] `siren.rs`; [AIO2] `AudioAlarmPlay`).

| use | `playMode` | `playTimes` | `onOff` | `playDuration` |
|---|---|---|---|---|
| sound n times | 0 | n | 1 (neolink sends 0) | 10 (neolink 0) |
| on until switched off | 2 | 1 | 1 | 10 |
| off | 2 | 1 | 0 | 10 |
| short warning sound | 4 | absent | absent | absent |

- Table: 1S [AIO2] except the neolink values. Status is pushed as 547, `SirenStatus` with `channel` and `status` (1S [AIO2]).
- One sound lasts about 5 s (INF from [AIO2], which counts `times` x 5 s).
- **Firmware fault:** "off" does not end a run started with mode 0. reolink_aio first sends "on" (mode 2), then "off" (1S).
- Some cameras refuse mode 2 "on"; reolink_aio then plays 2 times instead (1S).
- Mode 2 has no end of its own, like a move: a lost connection may leave the siren on (INF, Q14). **Prefer mode 0 with a small count.**

### 7.17 Talk: messages 10, 201, 202, 11

1. **10 read**, channel extension: `TalkAbility` with lists of `duplex` (`FDX`), `audioStreamMode` (`followVideoStream`; `mixAudioStream`) and
   `audioConfig`: `audioType` `adpcm`, `sampleRate` 16000, `samplePrecision` 16, `lengthPerEncoder` 1024, `soundTrack` `mono` (1S [NL-M], [NL-X] for the
   values). reolink_aio reports two-way audio only when `mixAudioStream` is listed (1S).
2. **201 write**: `TalkConfig` with `channelId`, one `duplex`, one `audioStreamMode` and one `audioConfig` chosen from the answer (1S [NL-X]).
   Status **422**: another client is talking, or an earlier talk was not ended. neolink sends 11 and tries again, as it says the
   official client does (1S). That cuts off the other speaker.
3. **202**: audio. The extension has `binaryData` 1 and `channelId`; the payload is binary and not XORed (5.2). Whether it is AES-encrypted
   at level 0x12 is Q19. Each block is an 8-byte packet header (`30 31 77 62`, then the size twice as u16 LE), 2 bytes `00 01`
   (or `00 7a`), a u16 with the block size divided (by 2, INF), then 4 bytes of predictor state and the block of `lengthPerEncoder` / 2 bytes of DVI-4
   ADPCM (1S [NL-X] `mediapacket.md`, `talk.rs`). [NL-M] says there is no answer; neolink's streaming path waits for one (sources disagree).
   Send at the speed of playback.
4. **11**, channel extension, no payload: end. It cuts off sound that is still playing (1S [NL-X]).

This is the only group that needs the binary mode of section 4.

### 7.18 Detection of people, vehicles and animals

Message 33 (7.3) carries it: `AItype` with `people`, `vehicle`, `dog_cat`, `face`, `other`. Messages 600 and 696 are pushed by cameras with the newer
detector (`aitype` bit 23): per `channel`, `YoloWorldType` elements with `type` (`person`, `motor vehicle`, `animal`, `package`, `non-motor vehicle`), and
in 696 also `subTypeList/subType` such as `dog` or `van` (1S [AIO2]). A type missing from the next message has ended (1S [AIO2]). Settings: 342 read
(`AiDetectCfg` with `chn` and `type`) gives `sensitivity` and `stayTime`; 343 writes it back (1S [AIO2]).

### 7.19 Switching RTSP, ONVIF and HTTP on

Messages 37 and 36 (7.4, 7.5) do it: **yes, each of these services can be switched on over port 9000** (2S: [NL-C] `services.rs`; [AIO2] `_login_try_ports`
switches HTTPS, RTSP and ONVIF on this way and waits 5 s for the web server to start).

| service | port | on by default? | confidence |
|---|---|---|---|
| Baichuan | 9000 | yes, except battery cameras | 1S [RL-1] |
| HTTP | 80 | no | 2S: [RG8] 2.1 "By default, http is turned off"; [RL-3] |
| HTTPS | 443 | disputed: [RG8] says nothing and its example shows it on; a staff post says all ports, HTTPS included, are off after updates to v3.1.0.764 and v3.1.0.804 | 1S [RL-6] |
| RTSP, ONVIF | 554, 8000 | no on "some models" [RL-3], and off after the same updates [RL-6] | 1S each |
| RTMP | 1935 | no on "some models" | 1S [RL-3] |

[RL-3] and [RL-6] were seen only as search excerpts (the pages refuse automated reading). Which firmware ships how is not listed
anywhere, so **read message 37, never assume**. An absent `enable` means that the camera cannot switch that service (1S [AIO2], [NL-C] for
RTMP). Some cameras have no HTTP API at all (`netPort`, 7.9).

Security (INF): each service switched on is another login surface on the camera. Nothing in 7.10 to 7.18 needs one, which is
a reason to stay on port 9000. A write of this kind falls under ADR 0012 section 9.

### 7.20 Other features seen

All 1S [AIO2] unless noted; named for completeness, not described.

| feature | messages |
|---|---|
| picture settings; day and night mode, exposure, anti-flicker | 26 read, 25 write (2S) |
| switching threshold for day and night | 296, 297 |
| siren on detection | 232, 231 |
| privacy mode (the camera sleeps) | 574 read, 575 write, 623 pushed |
| masked areas | 52, 53 |
| line, zone and lingering detection | 527 to 532 |
| volume settings | 264, 265 |
| tamper alarm | 763, 764 |
| a setting was changed by another client | 580 pushed, with `cmdId` of the setting to read again |

### 7.21 Which protocol for which feature

B = this note, H = `reolink-http.md`, O = `onvif-ptz.md`. "Conf." is the confidence of the recommended way.

| feature | offered by | how the camera reports it | conf. | use |
|---|---|---|---|---|
| abilities | B 199 + 151; H `GetAbility`; O `GetNodes` | itself | 2S | **B** |
| pan, tilt, stop | B 18; H `PtzCtrl`; O `ContinuousMove`, `Stop` | B `ptzType`; H `ptzType`; O a velocity space in the node | 2S | **B**, with the driver's own deadline (7.10) |
| speed | B, H, O | B `ptzControl` bit 6; H `supportPtzSpeed` | 1S | **B** |
| zoom and focus to a position | B 295; H `StartZoomFocus`; O `AbsoluteMove`, imaging `Move` | a range in 294 | 2S | **B** |
| point and zoom to a rectangle | B 445; H `Set3DPos` | `supportPtz3DLocation` | 1S | **B** |
| saved positions: list, go to, save | B 190, 19; H; O | `ptzPreset` above 0 | 2S (save 1S) | **B** |
| saved positions: delete | H `SetPtzPreset`; O `RemovePreset` | as above | 1S | H, if it is on; otherwise leave it out |
| patrol: list, start, stop | B 64, 18; H; O preset tours | a non-empty list | 1S | **B** |
| patrol: change | H `SetPtzPatrol`; O | H `ptzPatrol` | 1S | leave it to the Reolink app |
| home position (guard) | B 332, 331; H; O home position | B `ptzControl` bit 2; H `GetPtzGuard` answers | 1S | **B** |
| tracking | B 299, 300; H `GetAiCfg`, `SetAiCfg` | B `aitype` bit 7; H `aiTrack` | 1S (read 2S) | **B** |
| tracking limits | B 434, 435; H | B `aitype` bit 13; H `supportAITrackLimit` | 1S | **B** |
| infrared | B 208, 209; H; O `IRLamp` | B `ledState_rw` in 151; H `ledControl` | 2S | **B** |
| white light | B 288 to 291; H | B `ledCtrl` bits 1 and 2; H `floodLight`, `supportFLswitch` | 2S | **B** |
| siren | B 263; H `AudioAlarmPlay` | B `audioVersion` bit 2; H `supportAudioAlarm` | 2S | **B**, a count, not "on" |
| talk | B 10, 201, 202, 11 | B `ipcAudioTalk`, `audioTalk`, then 10 | 1S | **B**, later: binary mode |
| people, vehicles, animals | B 33 pushed; H `GetAiState` polled; O events | B `aitype`; H `support` per type | 2S | **B** |
| switch services on | B 36; H `SetNetPort` | `enable` present in 37 | 2S | **B** |

Why Baichuan (INF from the facts above):
- **Reliability:** Wardenlens already holds this session for events; movement, light and siren states are pushed on it. HTTP must be
  polled and its token expires. ONVIF covers only part of the list.
- **Login:** Baichuan sends a digest over a nonce (6.2), weak but not the password. HTTP sends the password itself, and its
  TLS certificate is normally self-signed. ONVIF sends a digest, usually over plain HTTP.
- **On by default:** only port 9000 is.
- **The one advantage of ONVIF:** `ContinuousMove` has a time-out on the camera's side. If Q14 shows that a camera turns on after a
  lost connection, this is the way to get a real stop, provided that the camera honours it (`onvif-ptz.md` Q1).

---

## 8. XML conventions

| fact | confidence | citation |
|---|---|---|
| Bodies are UTF-8 XML. The declaration the camera sends, and the one reolink_aio sends, is `<?xml version="1.0" encoding="UTF-8" ?>` (note the space before `?>`). neolink's writer omits the space and cameras accept that too. | 2S | [NL-M] examples; [AIO] `xmls.py`; [NL-C] `bc/xml.rs` `serialize` |
| The payload root is `<body>`. The extension root is `<Extension version="1.1">`. | 2S | [NL-C] `bc/xml.rs`; [AIO] `xmls.py`; [NL-M] |
| Top-level elements under `<body>` carry `version="1.1"`. Leaf elements carry no attributes. Element names are case-sensitive camelCase, with some irregular capitals (`AItype`, `channelId`, `timeStamp`). | 2S | same |
| Elements are separated by newlines with no indentation. Whitespace between elements is not significant to the camera. | 2S | [NL-M] examples; [AIO] `pretty_xml`; [NL-C] writes none |
| `body_len` counts **bytes** of the (encrypted) UTF-8 text, not characters. | 1S | [AIO] `send` (lengths taken after `encode("utf8")`) and `tests/test_baichuan_utf8_length.py` |
| No DOCTYPE or entities appear in any documented message. | INF | none of the examples have them. ADR 0012 refuses them. |
| A body may end with or without a trailing newline. Both are seen. | INF | [AIO] `LOGIN_XML` ends with a newline; [NL-C] writer does not |

Extension elements that may appear (not needed by Wardenlens): `binaryData`, `userName`, `token`, `channelId`,
`rfId`, `checkPos`, `checkValue`, `encryptLen`, `subChannel` (1S [NL-C] `bc/xml.rs` `Extension`; [AIO] `xmls.py`).

---

## 9. Test-vector guidance (synthetic only)

Rules: never use captured bytes, neolink's `samples/*.bin`, or any example bytes from the sources. Build vectors from
sections 3 to 7 with made-up inputs. The values below were computed for this note from the inputs shown, using the
description in this note and standard MD5 and AES-128-CFB128 tools (Python `hashlib`, `openssl enc -aes-128-cfb`). I
checked my reading of 5.2, 5.3 and 6.2 against three worked examples published in [HZ]'s docs; their inputs and outputs
are not reproduced here. Use these as **cross-checks**. The primary tests should be round-trips and properties.

### 9.1 Headers (hex, spaces between fields)

- Nonce request, channel 250, message number 0 (byte 13 = 0, bytes 14..15 = 0), level 0x12:
  `f0debc0a 01000000 00000000 fa 00 0000 12dc 1465` (20 bytes).
- Message 31 request, channel 250, byte 13 = 0, bytes 14..15 = 1:
  `f0debc0a 1f000000 00000000 fa 00 0100 0000 1464 00000000` (24 bytes).
- Build the rest by table: one per class in 3.2 (both lengths), status 200/400/401 replies, `body_len` 0 and non-zero,
  `payload_offset` 0, = body_len, and > body_len (reject).

### 9.2 XOR (key and rule from 5.2)

Plaintext: the 13 ASCII bytes `<?xml version`. Ciphertext by offset (byte 12):

| offset | ciphertext (hex) |
|---|---|
| 0 | `2312442636490e9a6d5e552434` |
| 1 | `100232360459887b5e4e233406` |
| 7 | `c4275256207d181a8a6b435422` |
| 8 | `2b1a4c2e3e41069265565d2c3c` |
| 250 | `fa8ed8feee2593b2b4c2c9fcec` |
| 251 | `8c9eeaee68c4a0a2c2d2fbec6a` |
| 255 | `3cdfaaaed885e0e27293bbacda` |

Offsets 0 and 8 differ even though `8 mod 8 = 0`, because the offset itself is also XORed in. Segment restart: XOR
an extension of length 5 and a payload separately, then check that the payload's first byte uses key index
`offset mod 8`, not `(offset + 5) mod 8`.

### 9.3 Digests and AES key (6.2, 5.3)

Inputs: user `wl-user`, password `correct horse`, nonce `WLTESTNONCE00001`.

| value | result |
|---|---|
| MD5(`wl-user` + nonce), full upper-case hex | `AE7F0D23E5E5FDEC992D3314E8118783` |
| user digest (31 chars) | `AE7F0D23E5E5FDEC992D3314E811878` |
| password digest (31 chars), from `correct horse` + nonce | `CE706F51978052652C54E9F3D00C92B` |
| AES key string, first 16 of upper-hex MD5(`WLTESTNONCE00001-correct horse`) | `4E60D5E7675CE35E` |
| AES key bytes (the ASCII of the string) | `34453630443545373637354345333545` |
| AES key with an empty password (MD5 of `WLTESTNONCE00001-`) | `C13D25FCDA981BE9` |

### 9.4 AES-128-CFB128 (5.3)

Key `4E60D5E7675CE35E` (ASCII), IV `0123456789abcdef` (ASCII). Plaintext: the 39 ASCII bytes
`<?xml version="1.0" encoding="UTF-8" ?>`. Ciphertext:
`b9fd8a7c9b9b2b73138232d78b7d4798883cf64f1d5362c4e75367b6896f2090e8420e50ed1dbc`.
It is 39 bytes (no padding) and spans three blocks, so it tests the feedback across block boundaries. Fresh IV per segment:
encrypting the 6 bytes `<body>` on their own gives `b9a09d758e85`. Its first byte equals the first byte above
(both plaintexts start with `<`), which shows the stream restarted at the IV.

### 9.5 Properties and round-trips (ticket acceptance criteria)

- encode → decode is the identity for every message in section 7, for each cipher (none, XOR at offsets {0, 250,
  251, 255}, AES with the key from 9.3).
- XOR is an involution for every offset 0..255 and any length, the empty segment included. AES decrypt∘encrypt is the
  identity for lengths 0, 1, 15, 16, 17, 31, 32, 33.
- For decode on arbitrary bytes: no panic. Reject a bad magic, an unknown class, `body_len` over the cap, or
  `payload_offset > body_len` **after reading only the header**, with no body buffer allocated. A truncated header or
  body asks for more input and never over-reads.
- Login messages: with AES negotiated, a msg_id 1 frame is still XOR-encoded. Use a table test over (msg_id, `LL`).
- Message 33 parsing: build bodies by hand from the 7.3 table. Cover `status` = `MD`, `none`, `MD,visitor`, an unknown
  token, and `AItype` absent, `none`, `people,vehicle`, and an unknown token. Cover several `AlarmEvent` elements, a
  non-zero `channelId`, unknown sibling elements, and elements in a different order.
- Message 37 parsing: all six elements, `enable` absent, an extra unknown element (to exercise ADR 0012's
  `UnsupportedFirmware` rule), and a port out of u16 range.
- Debug/SEC-6: the password, both digests, the nonce-derived AES key and the key string never appear in `Debug`
  output (the AES key is password-equivalent for the session).

---

## 10. Unknown ids and size limits

### 10.1 Unknown or unexpected message ids

- Cameras send unsolicited messages besides 33. reolink_aio handles dozens of pushed ids (for example 145, 252, 291,
  464 and 623), and the dissector names more than 100 ids (1S [AIO] `_parse_xml`; [NL-D] `message_types`; [NL-M]).
- Both implementations still **frame** such a message: they read the header, skip `body_len` bytes, and either route it or
  drop it (2S: [AIO] `parse_bc_data` "received unrequested message ..., dropping"; [NL-C] `bc/de.rs` parses every
  frame). A reply whose (msg_id, bytes 12..15) matches no pending request is likewise dropped (2S).
- **Recommendation (INF), consistent with ADR 0012:** the codec frames every message whose header passes validation and
  skips its body without decrypting or parsing it when the id is outside {1, 31, 33, 36, 37} (plus 93 and 2 if the
  subset is amended). It counts the drop. Skipping still applies the `body_len` cap. Do not hand the body to the XML parser.

### 10.2 Sizes seen in practice

| item | size | confidence / source |
|---|---|---|
| nonce reply body | 145 bytes (16-hex nonce); 175 bytes (battery camera, 22-char nonce) | 1S [NL-C] `bc/de.rs` tests |
| modern login request body | ~0x128 = 296 bytes | 1S [NL-M] message 1 header |
| login reply body | 0x62e = 1582 bytes ([NL-M] example); 2949 bytes ([NL-C] `test_bc_modern_login_success`) | 1S |
| old legacy login body (not sent) | 1836 bytes | 2S ([NL-C] `bc/ser.rs`, [NL-M]) |
| message 33 body | ~0xf0 = 240 bytes for one channel ([NL-M] gives `00 00 00 f0`, shown big-endian in that table) | 1S |
| **largest message the camera accepts** | reolink_aio caps outgoing messages at 38,000 bytes including the header: "If mess size exceeds 40.000, the connection is closed by the camera" | 1S [AIO] `MAX_MESS_SIZE` |
| receive side | no source caps received messages. Video frames (not used) are the large ones. | n/a |

ADR 0012's caps (1 MiB `body_len`, 64 KiB before login, XML limits) are well above every XML size seen. The
largest observed reply in our subset is the login reply, about 3 KB. Wardenlens's own requests are under 1 KB.

### 10.3 Byte-order caution about [NL-M]

[NL-M]'s header tables are inconsistent. The message 1 and 2 tables show bytes in wire order (`f0 de bc 0a`), while the
31, 33 and 93 tables show each field as a big-endian number (`0a bc de f0`, `00 00 00 1f`, class `64 14`). Read those tables
field by field and do not copy them as byte strings. The code of every implementation is unambiguous: wire order,
little-endian fields.

---

## 11. Open questions

| # | question | why it matters | how to settle |
|---|---|---|---|
| Q1 | Bytes 13..15: is byte 13 a stream type with a u16 counter (neolink), or are 13..15 a 24-bit counter (reolink_aio)? | The codec model. Both work, which suggests the camera echoes the bytes opaquely. | An owner-approved capture, or keep them opaque (3.3) |
| Q2 | What does reply level 0x03 mean? neolink rejects it although its own sample decodes with XOR; reolink_aio treats it as AES. | Battery cameras | A capture from a camera that answers 0x03, if the owner has one |
| Q3 | Which channel byte to send to a standalone camera: 0 (neolink) or 250/251 (reolink_aio)? Does the camera treat them differently, e.g. does message 31 need 251? | It also changes the XOR ciphertext | A capture or a test against an owner camera |
| Q4 | Failed-login status: 400 (neolink's sample) or 401 (reolink_aio), and does it vary by firmware? Which statuses mean `CredentialsRefused` and which mean a codec error? | ADR 0012 5.4 stops retrying on refusal | An owner-approved deliberate wrong-password attempt (counts against lock-out) |
| Q5 | After message 31, does the camera push the current `AlarmEventList` at once, or only on the next transition? reolink_aio re-sends 31 until a push arrives. | First-level semantics after `Connected` | A capture |
| Q6 | `timeStamp` in message 33: its epoch, unit and time zone. It is 0 when idle in all examples. | ADR 0007 arrival time | A capture during recording |
| Q7 | Does the message 37 reply hold elements beyond the six in 7.4 on some models or firmware? | ADR 0012 fails the read on an unmodelled element | Captures across the owner's models |
| Q8 | How long does a camera keep an idle authenticated TCP session? Is 60 s without traffic too long (the sources keep it alive at about 30 s with message 93)? | ADR 0012's liveness interval and its "nothing else is sent" | A capture or a soak test |
| Q9 | Does message 36 always reply? neolink says some cameras do not reply on success. | The configurator's success detection | Test on an owner camera that is lent for changes |
| Q10 | Are the `status` and `AItype` token lists complete? The sources list different sets. | The ticket keeps unknown values as counted `Other`, so nothing breaks | Captures over time |
| Q11 | Is there a server-side limit on simultaneous Baichuan sessions per camera? | ADR 0012 3.4 connection budget | Not documented by any source |
| Q12 | Are `command` values case-sensitive: `left` or `Left`, `zoomPos` or `ZoomPos`? | 7.10, 7.11: a wrong guess means a camera that does not move, or **does not stop** | Cannot be settled by reading. First write test on an owner camera: `stop` and `Stop` while it stands still, and look at the status |
| Q13 | Which ability covers guard, patrol, tracking, white light, siren and talk, and which status does a refused user get? | 7.8, 7.9: what to show to whom | Read only: 151 with all group names, once as administrator and once as a plain user. The status needs a write |
| Q14 | Does the camera stop, or the siren end, when the TCP connection drops? | 7.10, 7.16: safety of every move | Cannot be settled by reading. With the owner's consent: a slow move, drop the connection, then watch 542 and 433 on a second session |
| Q15 | Unit, zero and range of `pPos`, `tPos`, `leftLimit`, `rightLimit` | 7.10, 7.15: showing a direction | Read only: 433 and 434 while the owner turns the camera with the Reolink app |
| Q16 | Which ids does 190 return: only those in use, from 0 or from 1, how many at most? | 7.12: saving without overwriting | Read only: 190 before and after the owner saves a position in the app |
| Q17 | Which guard `timeout` values does the camera accept? | 7.14 | Read only: 332 after the owner sets another time in the app |
| Q18 | What happens to a manual move while tracking is on? | 7.15: the page must explain it | Read only: 299, then 542 and 433 while the owner steers in the app with tracking on |
| Q19 | Is the audio of 202 encrypted at level 0x12, and is each packet answered? | 7.17 | Not by reading: needs a talk session. Read only: 10 shows the formats |
| Q20 | Is the white light read with 289 or 438? | 7.16 | Read only: send both, compare |
| Q21 | Which services are on after a factory reset with the present firmware? | 7.19 | Read only: 37 before anything is changed on a new camera |

## Follow-ups for ADR 0012 (not protocol facts; for the controller)

1. Section 5.1's input rule (wire, Reolink and captures only; neolink not read) is superseded by the 2026-12-20 owner ruling.
2. Crypto item 30 (client nonce) has no protocol counterpart.
3. The message subset should allow 93 (keep-alive), and optionally 2 in reolink_aio's credential-free form.
4. Liveness: 93 at 30 s or less rather than 37 at 60 s, pending Q8.
5. Crypto item 25 can now name the facts: AES-128-CFB128, the fixed IV `0123456789abcdef` restarted per segment, the key
   = the first 16 upper-hex characters of MD5(nonce "-" password) as ASCII, and the XOR with the 8-byte key offset by the channel byte.

---

## 12. Sources

All were fetched on 2026-12-20 unless the row says otherwise. Source files were read in a scratch directory outside the repository and never executed.

| key | source | licence | what was used |
|---|---|---|---|
| [NL-P] | neolink, `dissector/protocol.md`, https://github.com/QuantumEntangledAndy/neolink/blob/master/dissector/protocol.md (commit 6e05e7844b5b50f89787d30bffcbbd3471bfcfde) | AGPL-3.0 (facts only) | header fields, XOR description, encryption flag, classes, AES description, login outline |
| [NL-M] | neolink, `dissector/messages.md`, same repository and commit | AGPL-3.0 (facts only) | per-message headers and XML examples for 1, 2, 31, 33, 93 |
| [NL-D] | neolink, `dissector/baichuan.lua` (Wireshark dissector), same repository and commit | AGPL-3.0 (header says "the Neolink contributors") | header offsets, classes and lengths, XOR and AES decrypt routines |
| [NL-C] | neolink, `crates/core/src/bc/{model,de,ser,crypto,codex,xml}.rs`, `crates/core/src/bc_protocol.rs`, `crates/core/src/bc_protocol/{login,logout,keepalive,ping,motion,services,credentials}.rs`, `crates/core/src/bc_protocol/connection/bcconn.rs`, same repository and commit | AGPL-3.0 (facts only) | everything marked [NL-C] |
| [AIO] | reolink_aio, `reolink_aio/baichuan/{baichuan,base_protocol,tcp_protocol,util,xmls}.py`, `tests/test_baichuan_utf8_length.py`, `README.md`, https://github.com/starkillerOG/reolink_aio (commit 59ab5aa014d9cf1997835c3ff6a37ba46ab80e8c) | MIT | everything marked [AIO]. Its README says the Baichuan part is based on neolink's authors' work. |
| [HZ] | `@hertzg/reolink-api`, `packages/@hertzg/reolink-api/{encoding/header.ts, encoding/cipher.ts, protocol/login.ts, protocol/params/alarm-event-list.ts, client.ts, adr/0001-client-keeps-the-subscription-alive.md}`, https://github.com/hertzg/jsr-monorepo (commit 49d9330f37b9dba6e44a325ed123854fc1ef13f2); listing https://jsr.io/@hertzg/reolink-api | GPL-2.0 (facts only) | corroboration; its ADR says it mirrors reolink_aio, so it is **not** counted as an independent source; worked examples used only to check this note's reading |
| [TTF] | George Hilliard (thirtythreeforty), "Hacking Reolink cameras for fun and profit", 2020-05, https://thirtythreeforty.net/posts/2020/05/hacking-reolink-cameras-for-fun-and-profit | blog post, all rights reserved (facts only) | magic, legacy/modern split, XOR is a scrambler, port 9000 |
| [RL-1] | Reolink Support, "What is the Media Port for Reolink Cameras", https://support.reolink.com/articles/900000628846-What-is-the-Media-Port-for-Reolink-Cameras/ | Reolink, all rights reserved | default port 9000, also called the Basic Service Port, on by default, configurable |
| [RL-2] | Reolink Community, "what protocol is the media port", https://community.reolink.com/topic/1240/what-protocol-is-the-media-port | Reolink forum | the protocol is proprietary, not a standard one. Known only from a search-engine excerpt: the page returned 404, and its mirror https://reolink.com/topic/what-protocol-is-the-media-port/ returned 503, on 2026-12-20 |
| [NL-X] | neolink, same commit as [NL-C], read 2027-01-01: `crates/core/src/bc/{model,xml}.rs`, `crates/core/src/bc_protocol/{abilityinfo,support,ptz,ledstate,floodlight,siren,talk}.rs`, `src/ptz/mod.rs`, `dissector/mediapacket.md` | AGPL-3.0 (facts only) | 7.8 to 7.17. [NL-M] was read again for messages 10, 18, 19, 58, 151, 190, 199, 201, 202, 288 to 299, 438 |
| [AIO2] | reolink_aio, a later commit than [AIO]: 2dcd81b46befa8d90462761ae64743acb8a2db03, read 2027-01-01: `reolink_aio/api.py`, `reolink_aio/enums.py`, `reolink_aio/const.py`, `reolink_aio/baichuan/{baichuan,xmls}.py` | MIT | 7.8 to 7.20. Same lineage as [AIO] |
| [HA-C] | Home Assistant, `homeassistant/components/reolink/{services.yaml,number.py}`, https://github.com/home-assistant/core (commit 831a1e83a513fc44816cae7ac31de832a14efd2e) | Apache-2.0 | ranges of speed, guard time and tracking limits. It uses reolink_aio, so it shares its lineage |
| [HA-D] | Home Assistant documentation, "Reolink", https://www.home-assistant.io/integrations/reolink/, read 2027-01-01 | CC BY-NC-SA 4.0 (facts only) | moves run until stop or the limit; guard; tracking; administrator account. Same lineage as [HA-C] |
| [RG8] | Reolink, "Camera HTTP API User Guide", version 8, 2023-4; see `reolink-http.md` Sources | Reolink, all rights reserved (facts only) | HTTP off by default; guard time |
| [RL-3] | Reolink Support, "How to Configure Reolink Ports Settings", https://support.reolink.com/articles/900000621783-How-to-Configure-Reolink-Ports-Settings/ | Reolink, all rights reserved | search excerpt only (the page answers 403), 2027-01-01 |
| [RL-4] | Reolink Support, "How to Add Admin/User Accounts to Reolink Cameras", https://support.reolink.com/articles/360011355734-How-to-Add-Admin-User-Accounts-to-Reolink-Cameras/ | Reolink, all rights reserved | search excerpt only, 2027-01-01 |
| [RL-5] | Reolink Community, "PTZ controls", https://community.reolink.com/topic/6418/ptz-controls/1 | Reolink forum | search excerpt only (the page answers 404), 2027-01-01 |
| [RL-6] | Reolink Community, staff post on port settings, https://community.reolink.com/topic/15846/step-by-step-guide-how-to-configure-reolink-port-settings or https://community.reolink.com/post/13012; the excerpt did not say which | Reolink forum | search excerpt only (the first page answers 403), 2027-01-01 |

Looked at but not used for facts: the neolink upstream https://github.com/thirtythreeforty/neolink (the origin of the
dissector; the maintained fork above was read instead) and the search listing for `bairelay` on docs.rs (an RTSP relay that
credits neolink; not read).
