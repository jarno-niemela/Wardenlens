//! The page clock and the deterministic random source (ADR 0011 section 4 "Clock", section 5 "Random").
//!
//! The clock script is registered in **every** allowed target with `Page.addScriptToEvaluateOnNewDocument`.
//! When the test advances the clock ([`Fixture::advance`](crate::Fixture::advance)) the harness, per target,
//! registers a new script at the new instant (it also runs in the current document, which only moves the
//! instant), **then** removes the old registration, so that a navigation between the two calls runs at least
//! one of them and, if both, the newer last. The reporter, the WebRTC wrapper and the random shim are
//! separate registrations that are never removed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::cdp::Cdp;
use crate::error::Error;
use crate::layers::Layers;
use crate::world::START_UNIX_MS;

const CLOCK: &str = include_str!("clock.js");
const RANDOM: &str = include_str!("random.js");

/// The marker around the instant in [`CLOCK`].
const MS_MARKER: &str = "/*MS*/0/*END*/";
/// The marker around the seed in [`RANDOM`].
const SEED_MARKER: &str = "/*SEED*/0/*END*/";

/// The seed of the page's random source: a constant, so a test draws the same numbers on every run.
pub(crate) const RANDOM_SEED: u32 = 0x5741_524E;

/// The largest instant a JavaScript `Date` can hold (ECMAScript: 8.64e15 milliseconds).
const MAX_DATE_MS: i64 = 8_640_000_000_000_000;

/// The clock script frozen at `unix_ms`. An instant outside what a `Date` can hold is clamped to it (a
/// `World::advance` by an absurd duration saturates the fake clock; the page then shows the end of time).
pub(crate) fn clock_source(unix_ms: i64) -> String {
    CLOCK.replacen(
        MS_MARKER,
        &unix_ms.clamp(-MAX_DATE_MS, MAX_DATE_MS).to_string(),
        1,
    )
}

/// The random shim with its seed.
pub(crate) fn random_source(seed: u32) -> String {
    RANDOM.replacen(SEED_MARKER, &seed.to_string(), 1)
}

/// What the clock script of one target currently says.
#[derive(Debug, Default)]
struct Applied {
    /// The identifier of the registration (`Page.removeScriptToEvaluateOnNewDocument`).
    id: Option<String>,
    /// The instant that registration was made at.
    ms: Option<i64>,
    /// Registrations that were replaced but could not be removed yet (the removal failed): retried by the
    /// next sync, so a failed removal leaks nothing and loses no identifier.
    stale: Vec<String>,
}

type Entry = Arc<tokio::sync::Mutex<Applied>>;

#[derive(Debug, Default)]
struct Targets {
    followed: BTreeMap<String, Entry>,
    /// Sessions that detached. A session id is never reused, so a detach that is handled **before** the
    /// target's set-up reaches the clock step must keep that step from registering it.
    forgotten: BTreeSet<String>,
}

/// The instant of the page clock and the targets whose clock script follows it. It starts at the fake
/// clock's start, [`START_UNIX_MS`].
#[derive(Debug)]
pub(crate) struct PageClock {
    ms: std::sync::atomic::AtomicI64,
    targets: std::sync::Mutex<Targets>,
}

impl Default for PageClock {
    fn default() -> Self {
        Self::at(START_UNIX_MS)
    }
}

impl PageClock {
    pub(crate) fn at(unix_ms: i64) -> Self {
        Self {
            ms: std::sync::atomic::AtomicI64::new(unix_ms),
            targets: std::sync::Mutex::default(),
        }
    }

    pub(crate) fn ms(&self) -> i64 {
        self.ms.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Moves the instant forward. **Monotone**: an instant earlier than the current one is ignored, so two
    /// overlapping advances whose calls finish in the other order still end at the later instant (the fake
    /// clock only moves forward too).
    pub(crate) fn set(&self, unix_ms: i64) {
        self.ms
            .fetch_max(unix_ms, std::sync::atomic::Ordering::SeqCst);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Targets> {
        self.targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Starts following `session` (**the only place an entry is made**): the existing entry when there is
    /// one, a new one otherwise, and `None` when the session detached already.
    fn register(&self, session: &str) -> Option<Entry> {
        let mut t = self.lock();
        if t.forgotten.contains(session) {
            return None;
        }
        Some(t.followed.entry(session.to_owned()).or_default().clone())
    }

    /// The entry of a session that is followed now; never makes one.
    fn existing(&self, session: &str) -> Option<Entry> {
        self.lock().followed.get(session).cloned()
    }

    fn is_registered(&self, session: &str) -> bool {
        self.lock().followed.contains_key(session)
    }

    /// Forgets a target that detached, for good.
    pub(crate) fn forget(&self, session: &str) {
        let mut t = self.lock();
        t.followed.remove(session);
        t.forgotten.insert(session.to_owned());
    }

    pub(crate) fn sessions(&self) -> Vec<String> {
        self.lock().followed.keys().cloned().collect()
    }
}

/// Starts following `session` and brings its clock script to the page clock's current instant: registers it
/// (running it in the current document too). **The set-up of a target calls this once**; a session that
/// detached before (or while) it ran is not registered, and that is success.
///
/// # Errors
///
/// See [`sync_entry`].
pub(crate) async fn sync_target(cdp: &Cdp, layers: &Layers, session: &str) -> Result<(), Error> {
    match layers.page_clock().register(session) {
        Some(entry) => sync_entry(cdp, layers, session, &entry).await,
        None => Ok(()),
    }
}

/// Brings the clock script of a followed target to the page clock's current instant: registers the new
/// one, then removes the old. Repeats until the instant it applied is the current one, so an `advance` that
/// ran meanwhile is not lost, never lets two calls for one target interleave (the entry's lock), and stops
/// quietly once the target is no longer followed (it detached while this waited for the lock or for Chrome).
///
/// # Errors
///
/// The CDP error of a step; [`Error::Protocol`] when `Page.addScriptToEvaluateOnNewDocument` answers no
/// identifier.
async fn sync_entry(cdp: &Cdp, layers: &Layers, session: &str, entry: &Entry) -> Result<(), Error> {
    let mut applied = entry.lock().await;
    loop {
        if !layers.page_clock().is_registered(session) {
            return Ok(());
        }
        let ms = layers.page_clock().ms();
        if applied.ms == Some(ms) && applied.stale.is_empty() {
            return Ok(());
        }
        if applied.ms != Some(ms) {
            let added = cdp
                .send(
                    Some(session),
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": clock_source(ms), "runImmediately": true }),
                )
                .await?;
            let id = added
                .get("identifier")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    Error::Protocol(
                        "Page.addScriptToEvaluateOnNewDocument returned no identifier".to_owned(),
                    )
                })?
                .to_owned();
            // The new identifier is kept **before** the old one is removed: a failed removal must not
            // lose it.
            if let Some(old) = applied.id.replace(id) {
                applied.stale.push(old);
            }
            applied.ms = Some(ms);
        }
        while let Some(old) = applied.stale.first().cloned() {
            cdp.send(
                Some(session),
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({ "identifier": old }),
            )
            .await?;
            applied.stale.remove(0);
        }
    }
}

/// Sets the page clock to `unix_ms` (never backwards) and brings every followed target to it. A target
/// that is not followed any more is skipped, never re-created.
///
/// A target that detached while this ran (its entry is gone) is not an error.
///
/// # Errors
///
/// The first error of a target that is still followed.
pub(crate) async fn follow(cdp: &Cdp, layers: &Layers, unix_ms: i64) -> Result<(), Error> {
    layers.page_clock().set(unix_ms);
    let mut first = None;
    for session in layers.page_clock().sessions() {
        let Some(entry) = layers.page_clock().existing(&session) else {
            continue;
        };
        if let Err(e) = sync_entry(cdp, layers, &session, &entry).await
            && layers.page_clock().is_registered(&session)
            && first.is_none()
        {
            first = Some(e);
        }
    }
    first.map_or(Ok(()), Err)
}

#[cfg(test)]
#[path = "clock_tests.rs"]
mod tests;
