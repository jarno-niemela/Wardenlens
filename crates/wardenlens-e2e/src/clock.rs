//! The page clock and the deterministic random source (ADR 0011 section 4 "Clock", section 5 "Random").
//!
//! The clock script is registered in **every** allowed target with `Page.addScriptToEvaluateOnNewDocument`.
//! When the test advances the clock ([`Fixture::advance`](crate::Fixture::advance)) the harness, per target,
//! registers a new script at the new instant (it also runs in the current document, which only moves the
//! instant), **then** removes the old registration, so that a navigation between the two calls runs at least
//! one of them and, if both, the newer last. The reporter, the WebRTC wrapper and the random shim are
//! separate registrations that are never removed.

use std::collections::BTreeMap;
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
}

type Entry = Arc<tokio::sync::Mutex<Applied>>;

/// The instant of the page clock and the targets whose clock script follows it. It starts at the fake
/// clock's start, [`START_UNIX_MS`].
#[derive(Debug)]
pub(crate) struct PageClock {
    ms: std::sync::atomic::AtomicI64,
    targets: std::sync::Mutex<BTreeMap<String, Entry>>,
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

    pub(crate) fn set(&self, unix_ms: i64) {
        self.ms.store(unix_ms, std::sync::atomic::Ordering::SeqCst);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Entry>> {
        self.targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The entry of `session`, made when it is new.
    fn entry(&self, session: &str) -> Entry {
        self.lock().entry(session.to_owned()).or_default().clone()
    }

    fn is_registered(&self, session: &str) -> bool {
        self.lock().contains_key(session)
    }

    /// Forgets a target that detached.
    pub(crate) fn forget(&self, session: &str) {
        self.lock().remove(session);
    }

    pub(crate) fn sessions(&self) -> Vec<String> {
        self.lock().keys().cloned().collect()
    }
}

/// Brings the clock script of `session` to the page clock's current instant: registers it (the first
/// time, running it in the current document too), or replaces it. Repeats until the instant it applied is
/// the current one, so an `advance` that ran meanwhile is not lost, and never lets two calls for one target
/// interleave (the entry's lock).
///
/// # Errors
///
/// The CDP error of a step; [`Error::Protocol`] when `Page.addScriptToEvaluateOnNewDocument` answers no
/// identifier.
pub(crate) async fn sync_target(cdp: &Cdp, layers: &Layers, session: &str) -> Result<(), Error> {
    let entry = layers.page_clock().entry(session);
    let mut applied = entry.lock().await;
    loop {
        let ms = layers.page_clock().ms();
        if applied.ms == Some(ms) {
            return Ok(());
        }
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
        if let Some(old) = applied.id.take() {
            cdp.send(
                Some(session),
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({ "identifier": old }),
            )
            .await?;
        }
        applied.id = Some(id);
        applied.ms = Some(ms);
    }
}

/// Sets the page clock to `unix_ms` and brings every registered target to it.
///
/// A target that detached while this ran (its entry is gone) is not an error.
///
/// # Errors
///
/// The first error of a target that is still registered.
pub(crate) async fn follow(cdp: &Cdp, layers: &Layers, unix_ms: i64) -> Result<(), Error> {
    layers.page_clock().set(unix_ms);
    let mut first = None;
    for session in layers.page_clock().sessions() {
        if let Err(e) = sync_target(cdp, layers, &session).await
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
