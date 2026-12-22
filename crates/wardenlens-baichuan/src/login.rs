//! The login exchange (note section 6): the nonce, the digests, the AES key, the login body and
//! the status of the login reply.
//!
//! Secrets: the password, the digests, the nonce and the AES key never appear in `Debug`
//! (SEC-6). Wiped on drop or on return: the raw and hex digest arrays, the [`LoginDigest`] and
//! [`Nonce`] strings, the [`AesKey`] and the plaintext login body ([`login_body`] returns it in
//! [`Zeroizing`], and `encode_request` seals it from there). Not wiped: the `&str` password and
//! user name the caller owns; the `Vec` that [`crate::Frame::open`] and `unseal` return (the
//! caller's decrypted reply); the finished request frame `encode_request` returns, which carries
//! the digests under the public XOR key; and the MD5 state of `md-5` 0.10, which holds up to 64
//! bytes of its input, the password included, and has no `zeroize` support (a residual of ADR
//! 0012 crypto item 24). Also not wiped: the nonce's own copy in the text of the `Nonce` element
//! of the parsed reply (`parse_nonce_reply` drops the document unwiped), and the stack copies of
//! the arrays that `hex_upper` and `md5_hex` return by value. `zeroize` does not promise to wipe
//! stack copies.

use std::fmt;

use md5::{Digest, Md5};
use zeroize::{Zeroize, Zeroizing};

use crate::body::{BodyError, DECL, parse_root};
use crate::cipher::AesKey;
use crate::xml::Doc;

const MAX_NONCE_BYTES: usize = 64;

/// The camera's nonce, an opaque string (note 6.1 step 2).
///
/// Validated once, here: 1 to 64 bytes of printable ASCII (`0x21` to `0x7e`) other than `<`,
/// `>` and `&`. Anything else is refused before it reaches a hash (note 6.1). The value is
/// secret-adjacent (the AES key derives from it), so `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct Nonce(String);

impl Nonce {
    /// Validates a nonce.
    ///
    /// # Errors
    ///
    /// [`BodyError::InvalidNonce`] when the length or a byte is outside the accepted set.
    pub fn new(text: &str) -> Result<Self, BodyError> {
        let ok = !text.is_empty()
            && text.len() <= MAX_NONCE_BYTES
            && text
                .bytes()
                .all(|b| (0x21..=0x7e).contains(&b) && !matches!(b, b'<' | b'>' | b'&'));
        if ok {
            Ok(Self(text.to_owned()))
        } else {
            Err(BodyError::InvalidNonce)
        }
    }
}

impl fmt::Debug for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Nonce(<redacted>)")
    }
}

impl Drop for Nonce {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// A login digest: 31 upper-case hex characters (note 6.2). Equivalent to the password for
/// one login, so `Debug` hides it and the buffer is wiped on drop.
pub struct LoginDigest(String);

impl LoginDigest {
    /// The 31 characters, for the login body. Handle as a secret.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for LoginDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LoginDigest(<redacted>)")
    }
}

impl Drop for LoginDigest {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

fn hex_upper(digest: &[u8; 16]) -> [u8; 32] {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = [0_u8; 32];
    let nibbles = digest.iter().flat_map(|b| [b >> 4, b & 0x0f]);
    for (o, n) in out.iter_mut().zip(nibbles) {
        *o = DIGITS.get(usize::from(n)).copied().unwrap_or(b'0');
    }
    out
}

fn md5_hex(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Md5::new();
    for part in parts {
        hasher.update(part);
    }
    let mut digest: [u8; 16] = hasher.finalize().into();
    let hex = hex_upper(&digest);
    digest.zeroize();
    hex
}

fn digest31(secret: &str, nonce: &Nonce) -> LoginDigest {
    let mut hex = md5_hex(&[secret.as_bytes(), nonce.0.as_bytes()]);
    // The 32nd digit is dropped on purpose: the camera compares 31 characters (note 6.2).
    let mut text = String::with_capacity(31);
    text.extend(hex.iter().take(31).map(|b| char::from(*b)));
    hex.zeroize();
    LoginDigest(text)
}

/// The user-name digest: `MD5(user + nonce)` in upper-case hex, cut to 31 characters
/// (note 6.2).
#[must_use]
pub fn user_digest(user: &str, nonce: &Nonce) -> LoginDigest {
    digest31(user, nonce)
}

/// The password digest: `MD5(password + nonce)` in upper-case hex, cut to 31 characters
/// (note 6.2).
#[must_use]
pub fn password_digest(password: &str, nonce: &Nonce) -> LoginDigest {
    digest31(password, nonce)
}

/// The session AES key (note 5.3): the first 16 upper-case hex characters of
/// `MD5(nonce + "-" + password)`, taken as 16 ASCII bytes. An empty password is allowed.
#[must_use]
pub fn aes_key(nonce: &Nonce, password: &str) -> AesKey {
    let mut hex = md5_hex(&[nonce.0.as_bytes(), b"-", password.as_bytes()]);
    let mut key = [0_u8; 16];
    for (k, h) in key.iter_mut().zip(hex.iter()) {
        *k = *h;
    }
    hex.zeroize();
    let out = AesKey::from_bytes(key);
    // `[u8; 16]` is `Copy`: the move left this local behind.
    key.zeroize();
    out
}

/// Builds the modern login body (note 6.1 step 3) from the two digests. Only hex digests and
/// fixed text go into it, so nothing needs escaping. The body is built in one allocation that
/// is large enough for it (a growth would leave an unwiped copy) and is wiped on drop (SEC-6).
#[must_use]
pub fn login_body(user: &LoginDigest, password: &LoginDigest) -> Zeroizing<Vec<u8>> {
    let mut s = Zeroizing::new(Vec::with_capacity(LOGIN_BODY_CAPACITY));
    for part in [
        DECL,
        "<body>\n<LoginUser version=\"1.1\">\n<userName>",
        user.as_str(),
        "</userName>\n<password>",
        password.as_str(),
        "</password>\n<userVer>1</userVer>\n</LoginUser>\n",
        "<LoginNet version=\"1.1\">\n<type>LAN</type>\n<udpPort>0</udpPort>\n</LoginNet>\n</body>\n",
    ] {
        s.extend_from_slice(part.as_bytes());
    }
    s
}

/// More than the longest login body (two 31-character digests), so the buffer never grows.
const LOGIN_BODY_CAPACITY: usize = 512;

/// Reads the nonce out of a decrypted nonce reply (note 6.1 step 2). Unknown elements are
/// ignored; the `type` element is not checked (only `md5` has been seen).
///
/// # Errors
///
/// [`BodyError`]: not a bounded XML document, no `Encryption/nonce`, or a nonce
/// [`Nonce::new`] refuses.
pub fn parse_nonce_reply(payload: &[u8]) -> Result<Nonce, BodyError> {
    let doc = parse_root(payload, "body")?;
    let enc = doc
        .children(Doc::ROOT)
        .find(|i| doc.name(*i) == "Encryption")
        .ok_or(BodyError::MissingElement("Encryption"))?;
    let node = doc
        .children(enc)
        .find(|i| doc.name(*i) == "nonce")
        .ok_or(BodyError::MissingElement("nonce"))?;
    Nonce::new(doc.text(node))
}

/// A decrypted login reply (note 6.1 step 4), reduced to what the session needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginReply {
    /// Whether the body holds a `DeviceInfo` element.
    pub has_device_info: bool,
    /// Direct children of `<body>` that are not `DeviceInfo`, ignored.
    pub ignored_elements: usize,
}

/// Reads a login reply body. Device fields are not modelled: nothing in them is needed to
/// continue, and none is kept.
///
/// # Errors
///
/// [`BodyError`] when the payload is not a bounded XML document with a `<body>` root.
pub fn parse_login_reply(payload: &[u8]) -> Result<LoginReply, BodyError> {
    let doc = parse_root(payload, "body")?;
    let mut has_device_info = false;
    let mut ignored_elements = 0_usize;
    for c in doc.children(Doc::ROOT) {
        if doc.name(c) == "DeviceInfo" {
            has_device_info = true;
        } else {
            ignored_elements = ignored_elements.saturating_add(1);
        }
    }
    Ok(LoginReply {
        has_device_info,
        ignored_elements,
    })
}

/// The status codes that mean "the login was refused" for [`classify_login_status`]
/// (note 3.4, question Q4): 400 (neolink's sample of a failed modern login), 401 (`reolink_aio`)
/// and 406 (an account device). The default errs towards stopping: the session layer must not
/// retry a refused login, which could lock the account (ADR 0012 5.4).
pub const DEFAULT_REFUSAL_STATUSES: [u16; 3] = [400, 401, 406];

/// What a login reply's status means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginStatus {
    /// 200: logged in.
    Accepted,
    /// A status in the caller's refusal set: the credential was refused.
    Refused(u16),
    /// Any other status. Not known to be a refusal (a codec or firmware problem, note 3.4 lists
    /// 201 and 300 as accepted by `reolink_aio`; this codec does not accept them), but until
    /// note Q4 is settled a firmware may answer a wrong password with a status outside the
    /// refusal set. The session layer must therefore not retry a login after **any** non-200
    /// reply: a retry loop on a wrong password locks the account (ADR 0012 5.4).
    Unexpected(u16),
}

/// Classifies the status of a login reply. `refusal` is the session layer's choice of the
/// statuses that mean a refused credential (question Q4); [`DEFAULT_REFUSAL_STATUSES`] is the
/// codec's recommendation.
#[must_use]
pub fn classify_login_status(status: u16, refusal: &[u16]) -> LoginStatus {
    if status == 200 {
        LoginStatus::Accepted
    } else if refusal.contains(&status) {
        LoginStatus::Refused(status)
    } else {
        LoginStatus::Unexpected(status)
    }
}
