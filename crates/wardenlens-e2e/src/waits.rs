//! Waits: DOM conditions, never sleeps (ADR 0011 section 5 item 6).
//!
//! - [`Session::wait_for`]: one primitive, a JavaScript condition, checked now, on every `MutationObserver`
//!   callback and on every animation frame (`wait.js`). The guard is [`WAIT_GUARD`]; a wait that never
//!   resolves fails with its own message, which lists the requests still in flight.
//! - [`Session::set_view`]: **the combined wait before every screenshot, and a re-wait that cannot race.** For
//!   every change of width or theme, in this order: (1) remove `data-wl-ready` from `<html>` and **wait for
//!   that command's reply**; (2) only then send `Emulation.setDeviceMetricsOverride` and
//!   `Emulation.setEmulatedMedia`; (3) run the loop. With the removal sent after the Emulation calls, the UI's
//!   `resize` handler can run first and set the attribute again, and the removal then wipes the UI's signal
//!   (M26: never re-set in 1 of 20 width changes, and the wait would have hung to its guard). **A step that
//!   changes neither width nor theme skips all three** (#469): the UI has no reason to set the attribute again,
//!   so a removal would hang the loop.
//!
//!   The loop runs one iteration at a time, an iteration being **one animation frame wait plus one protocol
//!   round trip** (so that the `Network` events queued before the answer are handled), and requires all of (a)
//!   the readiness attribute present, (b) the in-flight set empty, (c) `document.fonts.status === 'loaded'`.
//!   Any iteration in which one fails resets the count; the loop ends after [`STABLE_ITERATIONS`] consecutive
//!   iterations in which all three hold, and `document.fonts.ready` is then awaited once, separately. K = 3 is a
//!   margin for a UI that sets the attribute a frame or two before its last deferred work (M24), not part of the
//!   UI rule.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};

use crate::error::{Error, escape_controls};
use crate::layers::Layers;
use crate::session::Session;

/// The hang guard of a wait (TEST-5 (a)); the per-test timeout is 60 s, so a wait that never resolves fails
/// with its own message first.
pub(crate) const WAIT_GUARD: Duration = Duration::from_secs(20);

/// How much longer than the page-side deadline the harness waits for the answer of `wait_for`: the page
/// reports what it last saw, and only a page that cannot answer at all is cut off by the harness.
pub(crate) const ANSWER_GRACE: Duration = Duration::from_secs(5);

/// `K`: the consecutive iterations in which every condition holds before the loop ends.
pub(crate) const STABLE_ITERATIONS: u32 = 3;

/// The height of every shot (ADR 0011 section 5 item 1); the width is the test's.
pub(crate) const HEIGHT: u32 = 800;

/// The widest viewport a test can ask for: the ten shots of the matrix are all far below it, and Chrome's own
/// limit is 10 million.
pub const MAX_WIDTH: u32 = 10_000;

/// The attribute the UI sets on `<html>` when the route has rendered and nothing is scheduled for a later
/// frame (`wardenlens-ui`, `ready.rs`).
pub(crate) const READY_ATTRIBUTE: &str = "data-wl-ready";

const WAIT: &str = include_str!("wait.js");
const MS_MARKER: &str = "/*MS*/0/*END*/";
const COND_MARKER: &str = "/*COND*/false/*END*/";

/// The colour scheme to emulate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    /// `prefers-color-scheme: light`.
    Light,
    /// `prefers-color-scheme: dark`.
    Dark,
}

impl Theme {
    /// The media feature's value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// The expression of a wait for `condition` with a page-side deadline of `guard`.
pub(crate) fn wait_source(condition: &str, guard: Duration) -> String {
    // The deadline first: the condition is the test's text and is put in last, so nothing in it can be
    // taken for a marker.
    WAIT.replacen(MS_MARKER, &guard.as_millis().to_string(), 1)
        .replacen(COND_MARKER, condition, 1)
}

/// The expression that removes the readiness attribute (step 1 of the re-wait). A new document without a root element yet
/// (`?.`) has none.
fn remove_ready_source() -> String {
    format!("document.documentElement?.removeAttribute('{READY_ATTRIBUTE}')")
}

/// One iteration's probe: a promise of the readiness attribute and the font state, answered **in** an animation
/// frame.
fn probe_source() -> String {
    format!(
        "new Promise(function (r) {{ requestAnimationFrame(function () {{ r({{ ready: !!document.documentElement?.hasAttribute('{READY_ATTRIBUTE}'), fonts: document.fonts.status === 'loaded' }}); }}); }})"
    )
}

/// The page's own size and colour scheme: `[innerWidth, innerHeight, dark]`.
const VIEW_PROBE: &str =
    "[innerWidth, innerHeight, matchMedia('(prefers-color-scheme: dark)').matches]";

const FONTS_READY: &str = "document.fonts.ready.then(function () { return true; })";

/// `Emulation.setEmulatedMedia`: the colour scheme and **reduced motion** (ADR 0011 section 5 item 4 (a)), always
/// both, because the call replaces the whole list of features.
pub(crate) fn emulated_media(theme: Theme) -> Value {
    json!({
        "media": "",
        "features": [
            { "name": "prefers-color-scheme", "value": theme.as_str() },
            { "name": "prefers-reduced-motion", "value": "reduce" },
        ],
    })
}

/// What the last probe saw, for the failure message of a loop that did not settle.
#[derive(Debug, Clone, Copy, Default)]
struct Seen {
    probed: bool,
    ready: bool,
    fonts: bool,
}

/// The failure of a settle that did not finish within `guard`, naming what was missing at the last probe.
fn settle_timeout(
    width: u32,
    theme: Theme,
    guard: Duration,
    seen: Seen,
    flight: &[String],
) -> Error {
    let mut missing = Vec::new();
    if seen.probed {
        if !seen.ready {
            missing.push(format!("`{READY_ATTRIBUTE}` is not on <html>"));
        }
        if !seen.fonts {
            missing.push("`document.fonts.status` is not `loaded`".to_owned());
        }
    } else {
        missing.push("no probe was answered".to_owned());
    }
    if !flight.is_empty() {
        missing.push(format!("requests still in flight: {}", flight.join(", ")));
    }
    let detail = if missing.is_empty() {
        String::new()
    } else {
        format!("; {}", missing.join("; "))
    };
    Error::WaitTimeout {
        what: format!("the page settling at {width} px, {}", theme.as_str()),
        secs: guard.as_secs(),
        detail,
    }
}

impl Session {
    /// Waits until the JavaScript `condition` is true in the page: checked now, on every `MutationObserver`
    /// callback and on every animation frame. Never a sleep.
    ///
    /// # Errors
    ///
    /// [`Error::WaitTimeout`] when it does not hold within the 20 s guard (the message lists the requests
    /// still in flight and the last exception the condition threw); [`Error::Protocol`] when the expression
    /// does not compile, or the page is gone; any command error.
    pub async fn wait_for(&self, condition: &str) -> Result<(), Error> {
        self.wait_for_within(condition, WAIT_GUARD).await
    }

    /// [`Session::wait_for`] under a guard of `guard` instead of 20 s (a test of a wait that is meant to
    /// fail does not have to wait for the full guard).
    ///
    /// # Errors
    ///
    /// See [`Session::wait_for`].
    pub async fn wait_for_within(&self, condition: &str, guard: Duration) -> Result<(), Error> {
        let expression = wait_source(condition, guard);
        let answer = self
            .send_within(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
                guard.saturating_add(ANSWER_GRACE),
            )
            .await;
        let what = format!("wait_for({})", escape_controls(condition));
        let value = match answer {
            Ok(result) => Self::value_of(&expression, &result)?,
            Err(Error::CommandTimeout { .. }) => {
                return Err(self.timeout(what, guard, "; the page did not answer"));
            }
            Err(e) => return Err(e),
        };
        match value.get("ok").and_then(Value::as_bool) {
            Some(true) => return Ok(()),
            Some(false) => {}
            // Chrome was killed on purpose: the page cannot answer, and the end-of-test check says why.
            None if value.is_null() && self.ended_on_purpose() => return Ok(()),
            None => {
                return Err(Error::Protocol(format!(
                    "the wait answered {}, which has no boolean `ok`",
                    escape_controls(&value.to_string())
                )));
            }
        }
        let last = value.get("last").and_then(Value::as_str).unwrap_or("");
        let detail = if last.is_empty() {
            String::new()
        } else {
            format!(
                "; the condition's last exception: {}",
                escape_controls(last)
            )
        };
        Err(self.timeout(what, guard, &detail))
    }

    /// The timeout error, with the requests in flight listed.
    pub(crate) fn timeout(&self, what: String, guard: Duration, observed: &str) -> Error {
        let flight = self
            .layers()
            .map_or_else(Vec::new, |l| l.in_flight().summary());
        let listed = if flight.is_empty() {
            "no request is in flight".to_owned()
        } else {
            format!("requests still in flight: {}", flight.join(", "))
        };
        Error::WaitTimeout {
            what,
            secs: guard.as_secs(),
            detail: format!("; {listed}{observed}"),
        }
    }

    /// Puts the page at `width` px (the height is 800) and `theme`, and waits until it has settled: the
    /// combined wait of ADR 0011 section 5 item 6 (see the module documentation). **One call at a time**: two
    /// overlapping calls would race on the readiness attribute.
    ///
    /// # Errors
    ///
    /// [`Error::Settle`] for a width of 0 or over [`MAX_WIDTH`] and for a session that is not the adopted page;
    /// [`Error::WaitTimeout`] when the page does not settle within 20 s; any command error.
    pub async fn set_view(&self, width: u32, theme: Theme) -> Result<(), Error> {
        self.set_view_within(width, theme, WAIT_GUARD).await
    }

    /// [`Session::set_view`] under a guard of `guard` instead of 20 s.
    ///
    /// # Errors
    ///
    /// See [`Session::set_view`].
    pub async fn set_view_within(
        &self,
        width: u32,
        theme: Theme,
        guard: Duration,
    ) -> Result<(), Error> {
        let Some(layers) = self.layers() else {
            return Err(Error::Settle(
                "only the adopted page can be settled: this session has no layers".to_owned(),
            ));
        };
        if width == 0 || width > MAX_WIDTH {
            return Err(Error::Settle(format!(
                "a width of {width} is not between 1 and {MAX_WIDTH}"
            )));
        }
        // What has to be sent: a view the harness knows and that is the target needs nothing (#469); one it knows
        // and that differs needs the removal and the Emulation calls; one it does not know (before the first
        // call, or after a change that failed half way) may already be the one asked for, a change whose
        // Emulation took effect but whose reply was lost, and then no `resize` would come, so a removal would
        // hang the loop. The page says. The probe reads only the size and the scheme, so on a match the
        // Emulation calls are still sent (the scale factor and reduced motion are the harness's own, and the
        // calls are idempotent); only the removal and the re-wait for the attribute depend on a change.
        let (removal, emulation) = match layers.view() {
            Some(view) if view == (width, theme) => (false, false),
            Some(_) => (true, true),
            None => (!self.page_is_at(width, theme).await?, true),
        };
        if emulation {
            // Unknown until the change is complete: a failure half way is redone, never skipped.
            layers.set_view(None);
            if removal {
                // (1) and its reply, before anything else is sent.
                self.evaluate(&remove_ready_source()).await?;
            }
            // (2)
            self.send(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": width, "height": HEIGHT, "deviceScaleFactor": 1, "mobile": false }),
            )
            .await?;
            self.send("Emulation.setEmulatedMedia", emulated_media(theme))
                .await?;
            layers.set_view(Some((width, theme)));
        }
        // (3)
        let seen = Mutex::new(Seen::default());
        let settled = tokio::time::timeout(guard, self.until_stable(layers, &seen)).await;
        match settled {
            Ok(done) => done,
            Err(_elapsed) => {
                let s = *seen
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Err(settle_timeout(
                    width,
                    theme,
                    guard,
                    s,
                    &layers.in_flight().summary(),
                ))
            }
        }
    }

    /// Whether the page is already at `width` x 800 with the colour scheme `theme`.
    async fn page_is_at(&self, width: u32, theme: Theme) -> Result<bool, Error> {
        let now = self.evaluate(VIEW_PROBE).await?;
        let dark = theme == Theme::Dark;
        Ok(now == json!([width, HEIGHT, dark]))
    }

    /// The loop of step 3, then `document.fonts.ready`.
    async fn until_stable(&self, layers: &Layers, seen: &Mutex<Seen>) -> Result<(), Error> {
        let mut run = 0_u32;
        while run < STABLE_ITERATIONS {
            // Chrome was killed on purpose: the page cannot answer, and the end-of-test check says why.
            if self.ended_on_purpose() {
                return Ok(());
            }
            // One animation frame, one protocol round trip: the `Network` events that came before the answer
            // have been handled when it arrives.
            let probe = self.evaluate_awaited(&probe_source()).await?;
            let ready = probe.get("ready").and_then(Value::as_bool) == Some(true);
            let fonts = probe.get("fonts").and_then(Value::as_bool) == Some(true);
            *seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Seen {
                probed: true,
                ready,
                fonts,
            };
            if ready && fonts && layers.in_flight().is_empty() {
                run = run.saturating_add(1);
            } else {
                run = 0;
            }
        }
        self.evaluate_awaited(FONTS_READY).await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "waits_tests.rs"]
mod tests;
