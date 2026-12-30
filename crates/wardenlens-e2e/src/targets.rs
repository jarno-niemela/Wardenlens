//! The starting browser's targets (ADR 0011 section 3 item 7): adopt the command-line page, enable
//! browser-level auto-attach, and fail closed on any other attached target.

use std::time::Duration;

use serde_json::{Value, json};

use crate::POLL;
use crate::cdp::Cdp;
use crate::error::Error;
use crate::error::escape_controls;
use crate::layers::Layers;
use crate::monitor;
use crate::session::Session;

/// The `filter` of `Target.setAutoAttach` (ADR 0011 section 3 item 7 (b)): **exclude-style, ending in a
/// catch-all `{}`**, so that a target type Chrome adds later is attached (paused) and then refused by the
/// allow-list of [`crate::policy::target_allowed`], rather than silently never seen (#469: a list of
/// five included types did not fail closed). The three exclusions are Chrome's own defaults (`browser`,
/// `tab`) and the `browser_ui` targets Chrome itself starts with (`chrome://omnibox-popup.top-chrome/`,
/// M28): they are not pages of the test and the harness asserts none of them is ever attached.
pub(crate) const ATTACH_EXCLUDED: [&str; 3] = ["browser", "tab", "browser_ui"];

/// Picks the one `page` target of the starting browser from a `Target.getTargets` result.
///
/// `Ok(None)` when there is no page yet (the caller may wait); `Err` when there are two or more.
pub(crate) fn single_page(targets: &Value) -> Result<Option<String>, Error> {
    let infos = targets
        .get("targetInfos")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Protocol("Target.getTargets has no targetInfos array".to_owned()))?;
    let pages: Vec<&Value> = infos
        .iter()
        .filter(|i| i.get("type").and_then(Value::as_str) == Some("page"))
        .collect();
    match pages.as_slice() {
        [] => Ok(None),
        [one] => match one.get("targetId").and_then(Value::as_str) {
            Some(id) if !id.is_empty() => Ok(Some(id.to_owned())),
            _ => Err(Error::Protocol(
                "the starting page target has no targetId".to_owned(),
            )),
        },
        _ => Err(Error::StartingTargets {
            listed: listing(infos),
        }),
    }
}

/// `type url` pairs of a target list, for messages.
pub(crate) fn listing(infos: &[Value]) -> String {
    let parts: Vec<String> = infos
        .iter()
        .map(|i| {
            format!(
                "{} {}",
                escape_controls(i.get("type").and_then(Value::as_str).unwrap_or("?")),
                escape_controls(i.get("url").and_then(Value::as_str).unwrap_or("?"))
            )
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

/// The `Target.setAutoAttach` parameters of ADR 0011 section 3 item 7 (b).
pub(crate) fn auto_attach_params() -> Value {
    let mut filter: Vec<Value> = ATTACH_EXCLUDED
        .iter()
        .map(|t| json!({ "type": t, "exclude": true }))
        .collect();
    filter.push(json!({}));
    json!({
        "autoAttach": true,
        "waitForDebuggerOnStart": true,
        "flatten": true,
        "filter": filter,
    })
}

/// Polls `Target.getTargets` until the starting `page` target exists (it can appear late under load,
/// within `guard`); two or more pages fail at once. Returns its target id.
pub(crate) async fn wait_for_the_starting_page(
    cdp: &Cdp,
    guard: Duration,
) -> Result<String, Error> {
    let poll = async {
        loop {
            // Not `send`: its own guard is shorter. This one is longer than what is left of `guard`, which ends the wait.
            let targets = cdp
                .send_with_timeout(
                    None,
                    "Target.getTargets",
                    json!({}),
                    guard.saturating_add(POLL),
                )
                .await?;
            if let Some(id) = single_page(&targets)? {
                return Ok::<String, Error>(id);
            }
            tokio::time::sleep(POLL).await;
        }
    };
    match tokio::time::timeout(guard, poll).await {
        Ok(result) => result,
        Err(_elapsed) => {
            let targets = cdp.send(None, "Target.getTargets", json!({})).await?;
            let listed = targets
                .get("targetInfos")
                .and_then(Value::as_array)
                .map_or_default(|a| listing(a));
            Err(Error::StartingTargets { listed })
        }
    }
}

/// Installs the layers' handlers, enables browser-level auto-attach and waits until the adopted page has
/// its session with every layer on (the handlers do that on the dispatcher task). The harness never
/// creates a target and never attaches one itself: a second session on the same target (M28) would
/// duplicate every layer. Any other attached target is recorded as a violation and failed closed (every
/// request refused, the wrappers in its first document, resumed and left open; one whose layers cannot be
/// enabled is closed instead), see `monitor::Monitor::refuse`.
pub(crate) async fn adopt(
    cdp: &Cdp,
    layers: &Layers,
    target_id: &str,
    guard: Duration,
) -> Result<Session, Error> {
    let ready = monitor::install(cdp, layers, target_id);
    // Every target Chrome creates is announced, attached or not (a worker created a moment before the end
    // of a test may never be attached): `monitor::target_created` records the ones a test may not have.
    cdp.send(
        None,
        "Target.setDiscoverTargets",
        json!({ "discover": true }),
    )
    .await?;
    cdp.send(None, "Target.setAutoAttach", auto_attach_params())
        .await?;
    match tokio::time::timeout(guard, ready).await {
        Ok(Ok(result)) => result,
        Ok(Err(_dropped)) => Err(Error::Closed(
            cdp.closed_cause()
                .unwrap_or_else(|| "the event stream ended".to_owned()),
        )),
        Err(_elapsed) => Err(Error::CommandTimeout {
            method: "Target.attachedToTarget".to_owned(),
            secs: guard.as_secs(),
        }),
    }
}

#[cfg(test)]
#[path = "targets_tests.rs"]
mod tests;
