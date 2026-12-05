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
    pub(crate) fn ended_on_purpose(&self) -> bool {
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
        let answer = self.cdp.send(Some(&self.id), method, params).await;
        // Asked **after** the answer: the harness kills Chrome while the command is in flight.
        Self::settle_answer(self.ended_on_purpose(), answer)
    }

    /// [`Session::send`] under a hang guard of `timeout` instead of the connection's (the waits, whose guard is
    /// their own).
    ///
    /// # Errors
    ///
    /// See [`Session::send`].
    pub(crate) async fn send_within(
        &self,
        method: &str,
        params: Value,
        timeout: std::time::Duration,
    ) -> Result<Value, Error> {
        let answer = self
            .cdp
            .send_with_timeout(Some(&self.id), method, params, timeout)
            .await;
        // Asked **after** the answer, as in `send`.
        Self::settle_answer(self.ended_on_purpose(), answer)
    }

    /// Chrome was killed on purpose: the page cannot answer, and that is not a failure of the test's own
    /// command. `null` is the answer; the check reports what was recorded.
    fn settle_answer(ended_on_purpose: bool, answer: Result<Value, Error>) -> Result<Value, Error> {
        match answer {
            Err(Error::Closed(_)) if ended_on_purpose => Ok(Value::Null),
            other => other,
        }
    }

    /// The layers of the browser, when this is its adopted page.
    pub(crate) fn layers(&self) -> Option<&crate::layers::Layers> {
        self.layers.as_ref()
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
        self.evaluate_with(expression, false).await
    }

    /// [`Session::evaluate`] for an expression that is a promise: waits for it (`awaitPromise`) and returns
    /// what it resolved to. The wait is under the connection's command guard; [`Session::wait_for`] is the
    /// wait with its own guard and its own message.
    ///
    /// # Errors
    ///
    /// See [`Session::evaluate`]; a rejection is [`Error::Protocol`] too.
    pub async fn evaluate_awaited(&self, expression: &str) -> Result<Value, Error> {
        self.evaluate_with(expression, true).await
    }

    async fn evaluate_with(&self, expression: &str, await_promise: bool) -> Result<Value, Error> {
        // `awaitPromise` is left out when it is off, so a plain evaluation is sent as it always was.
        let params = if await_promise {
            json!({ "expression": expression, "returnByValue": true, "awaitPromise": true })
        } else {
            json!({ "expression": expression, "returnByValue": true })
        };
        let result = self.send("Runtime.evaluate", params).await?;
        Self::value_of(expression, &result)
    }

    /// The value of a `Runtime.evaluate` answer, or the exception it carries.
    pub(crate) fn value_of(expression: &str, result: &Value) -> Result<Value, Error> {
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
