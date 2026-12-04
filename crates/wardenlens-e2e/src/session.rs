//! A flat CDP session on one target: the page the harness adopted.

use serde_json::{Value, json};

use crate::cdp::{COMMAND_TIMEOUT, Cdp};
use crate::error::{Error, escape_controls};

/// A flat CDP session on one target.
#[derive(Debug, Clone)]
pub struct Session {
    cdp: Cdp,
    id: String,
    /// The layers of the browser, when this is its adopted page: used to tell a deliberate kill from a crash.
    layers: Option<crate::layers::Layers>,
}

impl Session {
    /// A session handle for the flat session `id` on `cdp`.
    pub(crate) fn new(cdp: Cdp, id: String) -> Self {
        Self {
            cdp,
            id,
            layers: None,
        }
    }

    /// The adopted page's session: it knows the layers, so that a command that fails because the harness
    /// **killed Chrome on purpose** (a refused target could not be held inert) is not a transport error.
    pub(crate) fn for_page(cdp: Cdp, id: String, layers: crate::layers::Layers) -> Self {
        Self {
            cdp,
            id,
            layers: Some(layers),
        }
    }

    /// Whether Chrome was killed by the harness because a refused target could not be held inert (ADR 0011
    /// M40): the verdict is then what the end-of-test check returns, and the page cannot answer.
    fn ended_on_purpose(&self) -> bool {
        self.layers
            .as_ref()
            .is_some_and(|l| !l.uninert().is_empty())
    }
}

impl Session {
    /// The session id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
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
        match self.cdp.send(Some(&self.id), method, params).await {
            // Chrome was killed on purpose: the page cannot answer, and that is not a failure of the test's
            // own command. `null` is the answer; the check reports what was recorded.
            Err(Error::Closed(_)) if self.ended_on_purpose() => Ok(Value::Null),
            other => other,
        }
    }

    /// Navigates to `url` and waits for its `load` event (under the 20 s command guard).
    ///
    /// # Errors
    ///
    /// A command error; [`Error::Protocol`] when Chrome refuses the navigation (`errorText`);
    /// [`Error::CommandTimeout`] when no load event arrives.
    pub async fn navigate(&self, url: &str) -> Result<(), Error> {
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
            Ok(false) if self.ended_on_purpose() => Ok(()),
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
