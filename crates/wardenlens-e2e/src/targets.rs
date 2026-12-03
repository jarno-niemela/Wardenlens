//! The starting browser's targets (ADR 0011 section 3 item 7): adopt the command-line page, enable
//! browser-level auto-attach, and fail closed on any other attached target.

use std::time::Duration;

use serde_json::{Value, json};

use crate::POLL;
use crate::cdp::{Cdp, Event};
use crate::error::Error;
use crate::error::escape_controls;
use crate::session::Session;

/// The wait for the starting page to appear in `Target.getTargets` (it can be late under load).
pub(crate) const FIRST_PAGE_GUARD: Duration = Duration::from_secs(8);

/// The target types auto-attach is allowed to attach (ADR 0011 section 3 item 7 (b)).
pub(crate) const ATTACH_TYPES: [&str; 5] = [
    "page",
    "iframe",
    "worker",
    "shared_worker",
    "service_worker",
];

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
    let filter: Vec<Value> = ATTACH_TYPES.iter().map(|t| json!({ "type": t })).collect();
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
            let targets = cdp.send(None, "Target.getTargets", json!({})).await?;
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

/// Enables browser-level auto-attach and waits for the session of the adopted page. The harness never
/// creates a target and never attaches one itself: a second session on the same target (M28) would
/// duplicate every layer. Any other attached target fails closed.
pub(crate) async fn adopt(cdp: &Cdp, target_id: &str, guard: Duration) -> Result<Session, Error> {
    let mut attached = cdp.subscribe("Target.attachedToTarget");
    cdp.send(None, "Target.setAutoAttach", auto_attach_params())
        .await?;
    match tokio::time::timeout(guard, attached.recv()).await {
        Ok(Some(event)) => session_from_event(cdp, target_id, &event),
        Ok(None) => Err(Error::Closed(
            cdp.closed_cause()
                .unwrap_or_else(|| "the event stream ended".to_owned()),
        )),
        Err(_elapsed) => Err(Error::CommandTimeout {
            method: "Target.attachedToTarget".to_owned(),
            secs: guard.as_secs(),
        }),
    }
}

/// The session of the adopted page from the first `Target.attachedToTarget` event; any other target is
/// refused, naming its (escaped) type and URL.
fn session_from_event(cdp: &Cdp, target_id: &str, event: &Event) -> Result<Session, Error> {
    let info = event.params.get("targetInfo");
    let field = |key: &str| {
        info.and_then(|i| i.get(key))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    if field("targetId") != target_id {
        return Err(Error::UnexpectedTarget {
            kind: escape_controls(&field("type")),
            url: escape_controls(&field("url")),
        });
    }
    let Some(session) = event.params.get("sessionId").and_then(Value::as_str) else {
        return Err(Error::Protocol(
            "Target.attachedToTarget without a sessionId".to_owned(),
        ));
    };
    Ok(Session::new(cdp.clone(), session.to_owned()))
}

#[cfg(test)]
#[path = "targets_tests.rs"]
mod tests;
