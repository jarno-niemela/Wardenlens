# Baichuan protocol note (Reolink "media port", TCP 9000)

Status: research note for ticket #316 (epic #17), written 2026-12-20 from public material only.
Audience: the implementer of `wardenlens-baichuan`, who writes the codec from this note alone.

## 0. Provenance and clean-room rules

- **Owner ruling (2026-12-20, on #316):** the protocol facts may be learnt from any public material, neolink's source and
  docs included. You may not copy code. This note describes the facts in prose and in byte tables written for this note.
  It contains no code from any source and no pseudocode lifted from one. The only verbatim protocol constants are the
  8-byte XOR key and the 16-byte AES IV. Both are fixed protocol constants and are cited.
- **This ruling supersedes ADR 0012 section 5.1, (a) to (c),** which allowed only wire observations, Reolink material
  and owner captures, and forbade reading neolink. ADR 0012 should be amended to match. That is for the controller, not this note.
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

Out of scope here: video and audio streams (message 3 and binary mode), UDP transport (battery cameras), the
device-to-device magic, and every other message id.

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
- Every request Wardenlens sends has `payload_offset = 0`: no extension (2S, both send 31, 36, 37, 93 and the modern login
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

All requests below use a 24-byte header with class `14 64`, status 0, payload_offset 0 and no extension (2S unless noted).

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

## Follow-ups for ADR 0012 (not protocol facts; for the controller)

1. Section 5.1's input rule (wire, Reolink and captures only; neolink not read) is superseded by the 2026-12-20 owner ruling.
2. Crypto item 30 (client nonce) has no protocol counterpart.
3. The message subset should allow 93 (keep-alive), and optionally 2 in reolink_aio's credential-free form.
4. Liveness: 93 at 30 s or less rather than 37 at 60 s, pending Q8.
5. Crypto item 25 can now name the facts: AES-128-CFB128, the fixed IV `0123456789abcdef` restarted per segment, the key
   = the first 16 upper-hex characters of MD5(nonce "-" password) as ASCII, and the XOR with the 8-byte key offset by the channel byte.

---

## 12. Sources

All were fetched on 2026-12-20. Source files were read in a scratch directory outside the repository and never executed.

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

Looked at but not used for facts: the neolink upstream https://github.com/thirtythreeforty/neolink (the origin of the
dissector; the maintained fork above was read instead) and the search listing for `bairelay` on docs.rs (an RTSP relay that
credits neolink; not read).
