//! Adversary round 4 of #470: the end-of-test decision "navigate or kill" is taken from
//! `Layers::uninert` **once, before any round trip**, while the refusal of a worker that is already
//! attached (its `UnexpectedTarget` is recorded) is still in flight. Deterministic: the fake Chrome holds
//! every command of the worker's session unanswered, so the refusal cannot finish before the check.

use serde_json::{Value, json};

use super::*;
use crate::session::Session;
use crate::testkit::{ok, scripted_peer};

/// Answers everything except what is sent on the worker's session `WS` (held: the refusal of the worker
/// is in flight) and `Target.closeTarget` (held: the close of a sessionless target is in flight). The
/// page's navigation is answered with its load event.
fn responder(cmd: &Value) -> Vec<Value> {
    if cmd["sessionId"] == "WS" || cmd["method"] == "Target.closeTarget" {
        return vec![];
    }
    let mut out = vec![ok(cmd, &json!({"result": {"value": 0}}))];
    if cmd["method"] == "Page.navigate" && cmd["sessionId"] == "S1" {
        out.push(json!({"method": "Page.loadEventFired", "sessionId": "S1", "params": {}}));
    }
    out
}

fn navigations(peer: &crate::testkit::Peer) -> Vec<Value> {
    peer.commands_of("Page.navigate")
}

/// A dedicated worker attached (refused, `UnexpectedTarget` recorded, its `Network.enable` sent) whose
/// `Fetch.enable` has not failed yet when the test ends: the end-of-test check must not navigate the page
/// (the navigation is what releases a paused dedicated worker, M40). Observed: it navigates, because
/// `uninert` is read before the refusal has finished.
#[tokio::test]
async fn adv470r4_a_worker_whose_refusal_is_in_flight_is_not_released_by_the_end_of_test_navigation()
 {
    let (cdp, mut peer) = scripted_peer(responder);
    let layers = Layers::new();
    let _ready = crate::monitor::install(&cdp, &layers, "PAGE");
    peer.push(
        &json!({"method": "Target.attachedToTarget", "sessionId": "S1", "params": {
            "targetInfo": {"targetId": "W1", "type": "worker", "url": "blob:http://127.0.0.1/x"},
            "waitingForDebugger": true, "sessionId": "WS",
        }}),
    );
    // The attach was handled and the refusal started.
    peer.expect("Network.enable", 1).await;
    let page = Session::new(cdp.clone(), "S1".to_owned());
    let kills = std::cell::Cell::new(0);
    let verdict = end_of_test(&cdp, &page, &layers, || kills.set(kills.get() + 1)).await;
    let navs = navigations(&peer);
    peer.finish(&cdp);
    assert!(
        navs.is_empty(),
        "the page was navigated (releasing the paused worker) while its refusal was in flight: {navs:?}; kills {}; verdict {verdict:?}",
        kills.get()
    );
}

/// The same for a refused target attached without a session: its only hold is `Target.closeTarget`, and
/// whether that worked is not known until it answers. The check must not navigate before then.
#[tokio::test]
async fn adv470r4_a_sessionless_target_whose_close_is_unanswered_is_not_released_by_the_navigation()
{
    let (cdp, mut peer) = scripted_peer(responder);
    let layers = Layers::new();
    let _ready = crate::monitor::install(&cdp, &layers, "PAGE");
    peer.push(&json!({"method": "Target.attachedToTarget", "params": {
        "targetInfo": {"targetId": "W2", "type": "worker", "url": "blob:http://127.0.0.1/y"},
        "waitingForDebugger": true,
    }}));
    peer.expect("Target.closeTarget", 1).await;
    let page = Session::new(cdp.clone(), "S1".to_owned());
    let verdict = end_of_test(&cdp, &page, &layers, || {}).await;
    let navs = navigations(&peer);
    peer.finish(&cdp);
    assert!(
        navs.is_empty(),
        "the page was navigated while the close of a refused target was unanswered: {navs:?}; verdict {verdict:?}"
    );
}

/// Control: once the refusal has failed (`Fetch.enable` not found), the check fences and kills, with no
/// navigation (the round-4 fix as designed).
#[tokio::test]
async fn adv470r4_control_a_worker_whose_refusal_failed_is_killed_not_navigated() {
    let (cdp, mut peer) = scripted_peer(|cmd| {
        if cmd["sessionId"] == "WS" && cmd["method"] == "Fetch.enable" {
            return vec![
                json!({"id": cmd["id"], "error": {"code": -32601, "message": "'Fetch.enable' wasn't found"}}),
            ];
        }
        if cmd["method"] == "Target.closeTarget" {
            return vec![
                json!({"id": cmd["id"], "error": {"code": -32602, "message": "Specified target doesn't support closing"}}),
            ];
        }
        responder(&json!({"method": cmd["method"], "id": cmd["id"]}))
    });
    let layers = Layers::new();
    let _ready = crate::monitor::install(&cdp, &layers, "PAGE");
    peer.push(
        &json!({"method": "Target.attachedToTarget", "sessionId": "S1", "params": {
            "targetInfo": {"targetId": "W1", "type": "worker", "url": "blob:http://127.0.0.1/x"},
            "waitingForDebugger": true, "sessionId": "WS",
        }}),
    );
    peer.expect("Target.closeTarget", 1).await;
    let page = Session::new(cdp.clone(), "S1".to_owned());
    let kills = std::cell::Cell::new(0);
    let verdict = end_of_test(&cdp, &page, &layers, || kills.set(kills.get() + 1)).await;
    let navs = navigations(&peer);
    peer.finish(&cdp);
    assert!(navs.is_empty(), "{navs:?}");
    assert_eq!(kills.get(), 1);
    assert!(verdict.is_err());
}
