//! Animations frozen, in three layers, and a stability check behind them (ADR 0011 section 5 item 4).
//!
//! (a) `prefers-reduced-motion: reduce` is emulated (at every target's set-up and with every theme change,
//! [`crate::waits::emulated_media`]), and the UI's stylesheet has the matching rule. (b) After every navigation
//! the harness creates an **inspector style sheet** ([`Session::install_sheet`]) with the rule that stops every
//! animation and transition, and `caret-color: transparent` (a blinking caret is a timer). (c) Immediately
//! before the shot ([`Session::freeze`]) the Web Animations are finished or paused, and what must hold at every
//! shot is asserted (`freeze.js`). **The generic net:** [`Session::capture_static`] takes shot A, waits **12
//! animation frames** (counted, not timed), takes shot B and requires them byte-identical; shot B is the one
//! that is compared with a baseline.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::POLL;
use crate::b64;
use crate::error::{Error, escape_controls};
use crate::report::peer_text;
use crate::session::Session;
use crate::waits::WAIT_GUARD;

const FREEZE: &str = include_str!("freeze.js");
const NODES_MARKER: &str = "/*NODES*/200000/*END*/";

/// The most elements the freeze walks (ADR 0011 section 5 item 4 (c)); over it the freeze fails.
pub(crate) const MAX_NODES: u32 = 200_000;

/// The freeze script with the element bound `max_nodes`.
pub(crate) fn freeze_source(max_nodes: u32) -> String {
    FREEZE.replacen(NODES_MARKER, &max_nodes.to_string(), 1)
}

/// The animation-frame count between shot A and shot B.
pub(crate) const STATIC_FRAMES: u32 = 12;

/// The custom property the inspector sheet sets on `:root`: its presence says the sheet is in **this** document
/// (a navigation makes a new one), so installing it is idempotent without any state on the Rust side.
const SHEET_MARKER: &str = "--wl-e2e-sheet";

/// The text of the inspector sheet. The last three rules are the live-tile mask (ADR 0011 section 5 item 7): everything
/// INSIDE a live tile's container is hidden (the descendant selector hides a child that would set `visibility: visible`
/// itself), and the container, which the UI's own CSS gives a fixed size, keeps painting its own box with a solid black
/// background, so nothing inside it varies while a regression in the tile's geometry still shows in a screenshot. The UI sets it on the tile's picture box and
/// the full-screen view's picture box (#637). The container's own `::before` and `::after` are hidden too (they are not
/// its descendants, so `[data-wl-live] *` does not reach them and they would inherit the container's visible state),
/// and so are the pseudo-elements of the descendants (a rule of their own could make one visible again).
pub(crate) const SHEET_TEXT: &str = ":root { --wl-e2e-sheet: 1; }\n\
*, *::before, *::after { animation: none !important; transition: none !important; caret-color: transparent !important; }\n\
[data-wl-live] * { visibility: hidden !important; }\n\
[data-wl-live] { background: #000 !important; }\n\
[data-wl-live]::before, [data-wl-live]::after, [data-wl-live] *::before, [data-wl-live] *::after { visibility: hidden !important; }\n";

/// What the page answers while its document has no root element: a new document is there before its first byte is parsed.
const NO_ROOT: &str = "no root element";

fn sheet_present_source() -> String {
    format!(
        "document.documentElement ? getComputedStyle(document.documentElement).getPropertyValue('{SHEET_MARKER}').trim() === '1' : '{NO_ROOT}'"
    )
}

/// The expression that waits `n` animation frames, counted.
pub(crate) fn frames_source(n: u32) -> String {
    format!(
        "new Promise(function (resolve) {{ var left = {n}; function frame() {{ left -= 1; if (left <= 0) {{ resolve(true); }} else {{ requestAnimationFrame(frame); }} }} requestAnimationFrame(frame); }})"
    )
}

impl Session {
    /// Creates the inspector style sheet in the current document unless it is there already (layer (b)). Call
    /// after every navigation; [`Fixture::open`](crate::Fixture::open) does. A document without a root element is not ready
    /// yet and is waited for.
    ///
    /// # Errors
    ///
    /// A command error; [`Error::WaitTimeout`] when the document has no root element within the 20 s guard;
    /// [`Error::Protocol`] when Chrome answers no frame or no style sheet id.
    pub async fn install_sheet(&self) -> Result<(), Error> {
        self.install_sheet_within(WAIT_GUARD).await
    }

    async fn install_sheet_within(&self, guard: Duration) -> Result<(), Error> {
        if self.has_sheet(guard).await? {
            return Ok(());
        }
        self.send("DOM.enable", json!({})).await?;
        self.send("CSS.enable", json!({})).await?;
        let tree = self.send("Page.getFrameTree", json!({})).await?;
        // Chrome was killed on purpose: the page cannot answer, and the end-of-test check says why.
        if tree.is_null() && self.ended_on_purpose() {
            return Ok(());
        }
        let frame = tree
            .pointer("/frameTree/frame/id")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Protocol("Page.getFrameTree returned no frame id".to_owned()))?
            .to_owned();
        let sheet = self
            .send("CSS.createStyleSheet", json!({ "frameId": frame }))
            .await?;
        let id = sheet
            .get("styleSheetId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Error::Protocol("CSS.createStyleSheet returned no styleSheetId".to_owned())
            })?
            .to_owned();
        self.send(
            "CSS.setStyleSheetText",
            json!({ "styleSheetId": id, "text": SHEET_TEXT }),
        )
        .await?;
        Ok(())
    }

    /// Whether the sheet is in the document, asked again until there is a root element.
    async fn has_sheet(&self, guard: Duration) -> Result<bool, Error> {
        let source = sheet_present_source();
        let mut answer = self.evaluate(&source).await?;
        if answer == NO_ROOT {
            let root = async {
                while answer == NO_ROOT {
                    tokio::time::sleep(POLL).await;
                    answer = self.evaluate(&source).await?;
                }
                Ok(())
            };
            tokio::time::timeout(guard, root)
                .await
                .unwrap_or_else(|_elapsed| {
                    let what = "the root element of the document".to_owned();
                    Err(self.timeout(what, guard, ""))
                })?;
        }
        Ok(answer == Value::Bool(true))
    }

    /// Layer (c): stops the playback of the Web Animations, brings each to rest and asserts what must hold at
    /// every shot (every animation `finished` or `paused`, no SMIL element, every `<svg>` paused). Also makes
    /// sure the inspector sheet is in the document.
    ///
    /// # Errors
    ///
    /// [`Error::PageNotFrozen`] listing every problem; a command error.
    pub async fn freeze(&self) -> Result<(), Error> {
        self.freeze_bounded(MAX_NODES).await
    }

    /// [`Session::freeze`] with the walk bounded to `max_nodes` elements instead of 200 000 (a test of the
    /// bound does not have to build 200 000 elements: the inspector's DOM events make that take minutes).
    ///
    /// # Errors
    ///
    /// See [`Session::freeze`].
    pub async fn freeze_bounded(&self, max_nodes: u32) -> Result<(), Error> {
        self.install_sheet().await?;
        self.send("Animation.enable", json!({})).await?;
        self.send("Animation.setPlaybackRate", json!({ "playbackRate": 0 }))
            .await?;
        let verdict = self.evaluate(&freeze_source(max_nodes)).await?;
        if verdict.is_null() && self.ended_on_purpose() {
            return Ok(());
        }
        let problems: Vec<String> = verdict
            .get("problems")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(peer_text)
                    .collect()
            })
            .ok_or_else(|| {
                Error::Protocol(format!(
                    "the freeze script answered {}",
                    escape_controls(&verdict.to_string())
                ))
            })?;
        if problems.is_empty() {
            Ok(())
        } else {
            Err(Error::PageNotFrozen { problems })
        }
    }

    /// One PNG of the viewport (`Page.captureScreenshot`).
    ///
    /// # Errors
    ///
    /// A command error; [`Error::Protocol`] when the answer has no `data` or it is not base64.
    pub async fn screenshot(&self) -> Result<Vec<u8>, Error> {
        let answer = self
            .send("Page.captureScreenshot", json!({ "format": "png" }))
            .await?;
        // Chrome was killed on purpose: there is no picture, and the end-of-test check says why.
        if answer.is_null() && self.ended_on_purpose() {
            return Ok(Vec::new());
        }
        let data = answer
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Protocol("Page.captureScreenshot returned no data".to_owned()))?;
        b64::decode(data).map_err(|e| {
            Error::Protocol(format!("Page.captureScreenshot returned bad base64: {e}"))
        })
    }

    /// Freezes the page ([`Session::freeze`]), takes shot A, waits 12 animation frames, freezes again, takes shot
    /// B and returns B if it is byte-identical to A.
    ///
    /// # Errors
    ///
    /// [`Error::PageNotStatic`] when they differ: both are written to `<dir>/<stem>-a.png` and `-b.png` and the
    /// message says where, or why they could not be written; anything [`Session::freeze`] and
    /// [`Session::screenshot`] return.
    pub async fn capture_static(&self, dir: &Path, stem: &str) -> Result<Vec<u8>, Error> {
        self.freeze().await?;
        let a = self.screenshot().await?;
        self.evaluate_awaited(&frames_source(STATIC_FRAMES)).await?;
        // The freeze and its check run before **every** shot, B included (ADR 0011 section 5 item 4 (c)): an
        // animation the page starts meanwhile is at rest in the shot that is compared.
        self.freeze().await?;
        let b = self.screenshot().await?;
        if a == b {
            return Ok(b);
        }
        let shorter = a.len().min(b.len());
        let longer = a.len().max(b.len());
        let differing = a
            .iter()
            .zip(&b)
            .filter(|(x, y)| x != y)
            .count()
            .saturating_add(longer.saturating_sub(shorter));
        let saved = match write_pair(dir, stem, &a, &b) {
            Ok(()) => format!("both shots are in {}", dir.display()),
            Err(e) => format!("the shots could not be written to {}: {e}", dir.display()),
        };
        Err(Error::PageNotStatic { differing, saved })
    }
}

/// Writes `<dir>/<stem>-a.png` and `-b.png`, creating `dir`. Never through a symlink (`O_NOFOLLOW`): the
/// directory is the harness's own, but a path in it that someone else made is not to be written through.
pub(crate) fn write_pair(dir: &Path, stem: &str, a: &[u8], b: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for (suffix, bytes) in [("a", a), ("b", b)] {
        let path = dir.join(format!("{stem}-{suffix}.png"));
        let nofollow = i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits())
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(nofollow)
            .open(&path)?;
        file.write_all(bytes)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "freeze_tests.rs"]
mod tests;
