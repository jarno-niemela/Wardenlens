//! A flat CDP session on one target: the page the harness adopted.

use serde_json::{Value, json};

use crate::cdp::{COMMAND_TIMEOUT, Cdp};
use crate::error::{Error, escape_controls};

/// A flat CDP session on one target.
#[derive(Debug, Clone)]
pub struct Session {
    cdp: Cdp,
    id: String,
    /// Set by the first [`Session::navigate`] (shared by every clone): a page that navigated has run page
    /// script, so the browser is not closed without the end-of-test check (see `Browser::teardown`).
    navigated: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Session {
    /// A session handle for the flat session `id` on `cdp`.
    pub(crate) fn new(cdp: Cdp, id: String) -> Self {
        Self {
            cdp,
            id,
            navigated: std::sync::Arc::default(),
        }
    }
}

impl Session {
    /// The session id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether this session (or a clone) ever navigated.
    pub(crate) fn has_navigated(&self) -> bool {
        self.navigated.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The connection this session lives on, for subscriptions.
    #[must_use]
    pub fn cdp(&self) -> &Cdp {
        &self.cdp
    }

    /// Sends a command on this session.
    ///
    /// # Errors
    ///
    /// See [`Cdp::send`].
    pub async fn send(&self, method: &str, params: Value) -> Result<Value, Error> {
        self.cdp.send(Some(&self.id), method, params).await
    }

    /// Navigates to `url` and waits for its `load` event (under the 20 s command guard).
    ///
    /// # Errors
    ///
    /// A command error; [`Error::Protocol`] when Chrome refuses the navigation (`errorText`);
    /// [`Error::CommandTimeout`] when no load event arrives.
    pub async fn navigate(&self, url: &str) -> Result<(), Error> {
        self.navigated
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut loaded = self.cdp.subscribe("Page.loadEventFired");
        let result = self.send("Page.navigate", json!({ "url": url })).await?;
        if let Some(text) = result.get("errorText").and_then(Value::as_str) {
            return Err(Error::Protocol(format!(
                "Page.navigate to {} failed: {}",
                escape_controls(url),
                escape_controls(text)
            )));
        }
        let wait = async {
            while let Some(ev) = loaded.recv().await {
                if ev.session_id.as_deref() == Some(self.id.as_str()) {
                    return true;
                }
            }
            false
        };
        match tokio::time::timeout(COMMAND_TIMEOUT, wait).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::Closed(
                self.cdp
                    .closed_cause()
                    .unwrap_or_else(|| "the event stream ended".to_owned()),
            )),
            Err(_elapsed) => Err(Error::CommandTimeout {
                method: "Page.loadEventFired".to_owned(),
                secs: COMMAND_TIMEOUT.as_secs(),
            }),
        }
    }

    /// Evaluates a JavaScript expression in the page and returns its value (by value).
    ///
    /// # Errors
    ///
    /// A command error; [`Error::Protocol`] when the expression throws.
    pub async fn evaluate(&self, expression: &str) -> Result<Value, Error> {
        let result = self
            .send(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true }),
            )
            .await?;
        if let Some(details) = result.get("exceptionDetails") {
            // The details carry text the page chose (an exception message): escaped like every peer text.
            return Err(Error::Protocol(format!(
                "{expression:?} threw: {}",
                escape_controls(&details.to_string())
            )));
        }
        Ok(result
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
