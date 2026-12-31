//! The password codec (ADR 0009 section 2.4 and 2.5): Argon2id hashing and verification with the
//! fixed parameters, the bounds on a stored string, and the dummy verification that makes every
//! login failure cost one verification.
//!
//! The index never hashes or compares a password (ADR 0004 section 9): this module is the only
//! place that does. A password is held in a [`SecretString`] and never appears in `Debug` or
//! trace output (SEC-6); the Argon2 memory is zeroised (the crate's `zeroize` feature).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use argon2::password_hash::{
    PasswordHash as Phc, PasswordHasher as _, PasswordVerifier as _, SaltString,
};
use argon2::{Algorithm, Argon2, Params, Version};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret as _, SecretString};
use wardenlens_core::user::PasswordHash;

/// Memory cost of a new hash, KiB (64 MiB).
pub(crate) const MEMORY_KIB: u32 = 65_536;
/// Passes of a new hash.
pub(crate) const ITERATIONS: u32 = 3;
/// Lanes of a new hash: one core per verification.
pub(crate) const LANES: u32 = 1;
/// Bytes of the derived key.
const OUTPUT_LEN: usize = 32;
/// Bytes of the random salt.
const SALT_LEN: usize = 16;
/// Shortest stored salt a verification accepts (Argon2's own minimum).
const MIN_SALT_BYTES: usize = 8;
/// Room to decode any stored salt a PHC string can hold.
const SALT_BUF: usize = 64;

/// Largest stored memory cost a verification accepts, KiB (128 MiB).
pub(crate) const MAX_STORED_MEMORY_KIB: u32 = 131_072;
/// Largest stored pass count a verification accepts.
pub(crate) const MAX_STORED_ITERATIONS: u32 = 10;
/// Largest stored lane count a verification accepts.
pub(crate) const MAX_STORED_LANES: u32 = 4;
/// The most bytes of a password checked (a longer one is the dummy path, never hashed).
pub(crate) const MAX_PASSWORD_BYTES: usize = 256;
/// KiB per semaphore unit (64 MiB).
const UNIT_KIB: u32 = 65_536;

/// Why a hash could not be made or a stored string is not usable. Each names the cause that was
/// observed (ERR-6); none carries a password or a hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PasswordError {
    /// The OS random source failed.
    Random,
    /// The Argon2 parameters were refused.
    Params,
    /// Hashing failed.
    Hash,
    /// The stored string is not a PHC string.
    Unparsable,
    /// The stored algorithm is not `argon2id`.
    WrongAlgorithm,
    /// The stored version is not `0x13`.
    WrongVersion,
    /// The stored memory, passes or lanes are above the bounds of ADR 0009 section 2.4.
    OutOfBounds,
    /// The stored salt is missing or shorter than 8 bytes: Argon2 would refuse it
    /// before doing any work.
    BadSalt,
    /// The stored hash part is missing or not 32 bytes.
    BadHashLength,
}

impl fmt::Display for PasswordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Random => "the random source failed",
            Self::Params => "the argon2 parameters were refused",
            Self::Hash => "hashing failed",
            Self::Unparsable => "the stored hash is not a PHC string",
            Self::WrongAlgorithm => "the stored hash is not argon2id",
            Self::WrongVersion => "the stored hash is not argon2 version 0x13",
            Self::OutOfBounds => "the stored hash parameters are above the accepted bounds",
            Self::BadSalt => "the stored hash has no salt or a salt under 8 bytes",
            Self::BadHashLength => "the stored hash part is missing or not 32 bytes",
        })
    }
}

impl std::error::Error for PasswordError {}

/// The `(m, t, p)` of a hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cost {
    pub(crate) memory_kib: u32,
    pub(crate) iterations: u32,
    pub(crate) lanes: u32,
}

impl Cost {
    /// The parameters of ADR 0009 section 2.4.
    pub(crate) const CURRENT: Self = Self {
        memory_kib: MEMORY_KIB,
        iterations: ITERATIONS,
        lanes: LANES,
    };

    /// Semaphore units a verification at this cost takes: `ceil(m / 64 MiB)`, at least 1.
    pub(crate) fn units(self) -> u32 {
        self.memory_kib.div_ceil(UNIT_KIB).max(1)
    }
}

/// Parses a stored string and applies the bounds of ADR 0009 section 2.4: only `argon2id`,
/// `v=19`, `m <= 128 MiB`, `t <= 10`, `p <= 4`.
///
/// # Errors
/// The [`PasswordError`] naming the rule that failed.
pub(crate) fn stored_cost(stored: &str) -> Result<Cost, PasswordError> {
    let phc = Phc::new(stored).map_err(|_| PasswordError::Unparsable)?;
    stored_cost_of(&phc)
}

fn stored_cost_of(phc: &Phc<'_>) -> Result<Cost, PasswordError> {
    if phc.algorithm.as_str() != "argon2id" {
        return Err(PasswordError::WrongAlgorithm);
    }
    if phc.version != Some(0x13) {
        return Err(PasswordError::WrongVersion);
    }
    check_shape(phc)?;
    let p = Params::try_from(phc).map_err(|_| PasswordError::Unparsable)?;
    let cost = Cost {
        memory_kib: p.m_cost(),
        iterations: p.t_cost(),
        lanes: p.p_cost(),
    };
    if cost.memory_kib > MAX_STORED_MEMORY_KIB
        || cost.iterations > MAX_STORED_ITERATIONS
        || cost.lanes > MAX_STORED_LANES
    {
        return Err(PasswordError::OutOfBounds);
    }
    Ok(cost)
}

/// A hash that Argon2 would refuse before doing any work (no salt, a short salt, no hash part)
/// must not reach a verification: it would return at once and tell an attacker that this user's
/// stored hash is the broken one (ADR 0009 section 2.5, equal-cost failures).
fn check_shape(phc: &Phc<'_>) -> Result<(), PasswordError> {
    let mut buf = [0u8; SALT_BUF];
    let salt_ok = phc
        .salt
        .and_then(|s| s.decode_b64(&mut buf).ok().map(<[u8]>::len))
        .is_some_and(|n| n >= MIN_SALT_BYTES);
    if !salt_ok {
        return Err(PasswordError::BadSalt);
    }
    if phc.hash.map(|h| h.len()) != Some(OUTPUT_LEN) {
        return Err(PasswordError::BadHashLength);
    }
    Ok(())
}

/// What a verification decided.
#[derive(Debug, Clone)]
pub(crate) enum Verdict {
    /// The password is the stored one. `rehash` is the new hash to write when the stored
    /// parameters differ from the current ones (computed here, so the caller's units cover it).
    Match { rehash: Option<PasswordHash> },
    /// Anything else: wrong password, no such user, an unusable stored hash, an over-long
    /// password. All of them cost one verification.
    NoMatch,
}

/// The codec: the current cost, the start-up dummy hash and the verification counter (the test
/// seam of ADR 0009 section 2.5, which counts verifications and never times them).
pub(crate) struct PasswordCodec {
    current: Cost,
    dummy: String,
    verifications: AtomicU64,
    /// Test seam: how many hashes run at once, and a gate that holds them.
    #[cfg(test)]
    pub(crate) probe: HashProbe,
}

/// A test gauge of hashes running at once, with a gate that can hold every hash at its start.
#[cfg(test)]
pub(crate) struct HashProbe {
    state: std::sync::Mutex<ProbeState>,
    changed: std::sync::Condvar,
}

#[cfg(test)]
struct ProbeState {
    running: u64,
    peak: u64,
    open: bool,
}

#[cfg(test)]
impl Default for HashProbe {
    fn default() -> Self {
        Self {
            state: std::sync::Mutex::new(ProbeState {
                running: 0,
                peak: 0,
                open: true,
            }),
            changed: std::sync::Condvar::new(),
        }
    }
}

#[cfg(test)]
pub(crate) struct Running<'a>(&'a HashProbe);

#[cfg(test)]
impl HashProbe {
    fn lock(&self) -> std::sync::MutexGuard<'_, ProbeState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Counts a hash in and holds it while the gate is closed.
    fn enter(&self) -> Running<'_> {
        let mut s = self.lock();
        s.running = s.running.saturating_add(1);
        s.peak = s.peak.max(s.running);
        self.changed.notify_all();
        while !s.open {
            s = self
                .changed
                .wait(s)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        Running(self)
    }

    pub(crate) fn close_gate(&self) {
        self.lock().open = false;
    }

    pub(crate) fn open_gate(&self) {
        self.lock().open = true;
        self.changed.notify_all();
    }

    /// Blocks until `n` hashes are running (a 30 s hang guard).
    pub(crate) fn wait_running(&self, n: u64) {
        let mut s = self.lock();
        let deadline = std::time::Instant::now()
            .checked_add(std::time::Duration::from_secs(30))
            .unwrap_or_else(std::time::Instant::now);
        while s.running < n {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!left.is_zero(), "hang guard: {n} hashes never ran");
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    pub(crate) fn running(&self) -> u64 {
        self.lock().running
    }

    pub(crate) fn peak(&self) -> u64 {
        self.lock().peak
    }
}

#[cfg(test)]
impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        s.running = s.running.saturating_sub(1);
        drop(s);
        self.0.changed.notify_all();
    }
}

impl fmt::Debug for PasswordCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordCodec")
            .field("current", &self.current)
            .finish_non_exhaustive()
    }
}

impl PasswordCodec {
    /// The codec with the ADR parameters; makes the dummy hash (one hash, about 0.2 s).
    ///
    /// # Errors
    /// [`PasswordError`] when the random source or hashing fails.
    pub(crate) fn new() -> Result<Self, PasswordError> {
        Self::with_cost(Cost::CURRENT)
    }

    /// A codec with another "current" cost. Production uses [`Self::new`]; tests use a cheap one.
    ///
    /// # Errors
    /// [`PasswordError`] when the random source or hashing fails.
    pub(crate) fn with_cost(current: Cost) -> Result<Self, PasswordError> {
        let mut junk = [0u8; 24];
        getrandom::fill(&mut junk).map_err(|_| PasswordError::Random)?;
        let dummy = hash_at(current, &junk)?;
        Ok(Self {
            current,
            dummy,
            verifications: AtomicU64::new(0),
            #[cfg(test)]
            probe: HashProbe::default(),
        })
    }

    /// One Argon2id verification, counted **after** the hash actually ran: a verification that
    /// Argon2 refused before doing any work is not counted, so a skipped hash cannot count (the
    /// seam of ADR 0009 section 2.5).
    fn verify_counted(&self, stored: &str, password: &[u8]) -> Check {
        #[cfg(test)]
        let _running = self.probe.enter();
        let check = verify_text(stored, password);
        if check != Check::Unverifiable {
            self.verifications.fetch_add(1, Ordering::SeqCst);
        }
        check
    }

    /// Verifies against a stored string whose cost has been bounded. Any error other than a plain
    /// mismatch (the string could not be verified at all) also runs the dummy, so the answer
    /// costs one full verification whatever is wrong with the stored hash.
    pub(crate) fn verify_bounded(&self, stored: &str, password: &[u8]) -> Check {
        let check = self.verify_counted(stored, password);
        if check == Check::Unverifiable {
            let _ = self.verify_counted(&self.dummy, password);
        }
        check
    }

    /// Verifications run so far (test seam).
    #[cfg(test)]
    pub(crate) fn verifications(&self) -> u64 {
        self.verifications.load(Ordering::SeqCst)
    }

    /// Hashes a password with the current cost and a fresh random salt.
    ///
    /// # Errors
    /// [`PasswordError`] when the random source or hashing fails, or the result is not a valid
    /// stored hash.
    pub(crate) fn hash(&self, password: &SecretString) -> Result<PasswordHash, PasswordError> {
        hash_with(self.current, password)
    }

    /// Units a verification of `stored` will take (1 for the dummy path), and whether the stored
    /// hash is usable. An unusable one still takes one unit: it runs the dummy.
    pub(crate) fn units_for(&self, stored: Option<&PasswordHash>) -> u32 {
        stored
            .and_then(|h| stored_cost(h.expose()).ok())
            .map_or(self.current.units(), Cost::units)
    }

    /// Runs **exactly one** Argon2id verification (ADR 0009 section 2.5): against `stored`, or
    /// against the dummy when there is none, when it is out of bounds or unparsable, or when the
    /// password is over [`MAX_PASSWORD_BYTES`]. Only a verification of a real stored hash with the
    /// right password is a match, and then a stale-parameter hash is recomputed here.
    ///
    /// Blocking: run it on the blocking pool.
    pub(crate) fn verify(&self, stored: Option<&PasswordHash>, password: &SecretString) -> Verdict {
        let bytes = password.expose_secret().as_bytes();
        let usable = stored
            .filter(|_| bytes.len() <= MAX_PASSWORD_BYTES)
            .and_then(|h| match stored_cost(h.expose()) {
                Ok(cost) => Some((h, cost)),
                Err(e) => {
                    tracing::warn!(cause = %e, "a stored password hash is not usable");
                    None
                }
            });
        let Some((hash, cost)) = usable else {
            // The dummy: same work, never a match. An over-long password is capped so the cost
            // is the same whatever its length.
            let capped = bytes.get(..MAX_PASSWORD_BYTES).unwrap_or(bytes);
            let _ = self.verify_counted(&self.dummy, capped);
            return Verdict::NoMatch;
        };
        if self.verify_bounded(hash.expose(), bytes) != Check::Match {
            return Verdict::NoMatch;
        }
        let rehash = if cost == self.current {
            None
        } else {
            match self.hash(password) {
                Ok(h) => Some(h),
                Err(e) => {
                    tracing::warn!(cause = %e, "rehash on login skipped");
                    None
                }
            }
        };
        Verdict::Match { rehash }
    }
}

fn hash_with(cost: Cost, password: &SecretString) -> Result<PasswordHash, PasswordError> {
    let text = hash_at(cost, password.expose_secret().as_bytes())?;
    PasswordHash::new(&text).map_err(|_| PasswordError::Hash)
}

/// Hashes a new password at the current cost of ADR 0009 section 2.4, the cost a login verifies at, with a fresh random
/// salt (`wardenlens user add` and `user passwd`, #294). Does not build a codec, so it does not
/// make a dummy hash.
///
/// # Errors
/// [`PasswordError`] when the random source or hashing fails.
pub fn hash_new_password(password: &SecretString) -> Result<PasswordHash, PasswordError> {
    hash_with(Cost::CURRENT, password)
}

/// The characters of a generated password: 32, so a random byte gives one without bias, and none
/// that is easily taken for another (`i`, `l`, `o` and `u` are missing).
const GENERATED_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
/// Random characters of a generated password, 5 bits each.
const GENERATED_CHARS: usize = 20;
/// Characters between two hyphens.
const GENERATED_GROUP: usize = 5;
/// Bytes of the whole text, hyphens included.
const GENERATED_LEN: usize = GENERATED_CHARS + (GENERATED_CHARS - 1) / GENERATED_GROUP;

/// A password for somebody else, from the operating system's random source: 100 random bits as
/// four groups of five characters. The hyphens belong to it (ADR 0020 section 4). It is shown once
/// and stored only as its hash, with [`PasswordOrigin::Generated`].
///
/// [`PasswordOrigin::Generated`]: wardenlens_core::user_change::PasswordOrigin::Generated
///
/// # Errors
/// [`PasswordError::Random`] when the random source fails.
pub fn generate_password() -> Result<SecretString, PasswordError> {
    generate_from(|bytes| getrandom::fill(bytes).map_err(|_| PasswordError::Random))
}

fn generate_from(
    fill: impl FnOnce(&mut [u8]) -> Result<(), PasswordError>,
) -> Result<SecretString, PasswordError> {
    let mut random = Zeroizing::new([0u8; GENERATED_CHARS]);
    fill(&mut *random)?;
    Ok(SecretString::from(generated_text(&random)))
}

/// The buffer has exactly the size of the text: neither growing nor the conversion to a
/// [`SecretString`], which drops spare room, may move it and leave a copy behind.
fn generated_text(random: &[u8; GENERATED_CHARS]) -> String {
    let mut text = String::with_capacity(GENERATED_LEN);
    for (i, byte) in random.iter().enumerate() {
        if i > 0 && i.is_multiple_of(GENERATED_GROUP) {
            text.push('-');
        }
        let at = usize::from(byte % 32);
        text.extend(GENERATED_ALPHABET.get(at).copied().map(char::from));
    }
    text
}

/// True if `password` is the password `stored` was made from, decided by the production codec
/// (`PasswordCodec::verify`, the path a login takes), so a hash made by [`hash_new_password`] can
/// be checked against what the operator typed. Any other outcome is `false`: a wrong password,
/// an unusable stored hash, or a codec that could not be built.
///
/// Blocking and costly (a dummy hash and one verification, about 0.4 s): for tools and tests, not
/// for a request path.
#[must_use]
pub fn verify_stored(stored: &PasswordHash, password: &SecretString) -> bool {
    PasswordCodec::new()
        .is_ok_and(|codec| matches!(codec.verify(Some(stored), password), Verdict::Match { .. }))
}

fn argon(cost: Cost) -> Result<Argon2<'static>, PasswordError> {
    let params = Params::new(
        cost.memory_kib,
        cost.iterations,
        cost.lanes,
        Some(OUTPUT_LEN),
    )
    .map_err(|_| PasswordError::Params)?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

fn hash_at(cost: Cost, password: &[u8]) -> Result<String, PasswordError> {
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt).map_err(|_| PasswordError::Random)?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| PasswordError::Hash)?;
    argon(cost)?
        .hash_password(password, &salt)
        .map(|h| h.to_string())
        .map_err(|_| PasswordError::Hash)
}

/// What one attempt to verify found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    /// The password is the stored one.
    Match,
    /// Argon2 ran and the password is not the stored one.
    Mismatch,
    /// Argon2 refused the stored string before doing any work.
    Unverifiable,
}

/// Verifies against a PHC string; the comparison inside the crate is constant time.
fn verify_text(stored: &str, password: &[u8]) -> Check {
    let Ok(phc) = Phc::new(stored) else {
        return Check::Unverifiable;
    };
    // The crate answers "mismatch" at once for a missing hash part: that is not a verification.
    if check_shape(&phc).is_err() {
        return Check::Unverifiable;
    }
    // The parameters come from the string itself, which the caller has bounded.
    match Argon2::default().verify_password(password, &phc) {
        Ok(()) => Check::Match,
        Err(argon2::password_hash::Error::Password) => Check::Mismatch,
        Err(_) => Check::Unverifiable,
    }
}

#[cfg(test)]
mod tests;
