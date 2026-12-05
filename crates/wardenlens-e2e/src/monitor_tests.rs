//! Unit tests of `monitor`, against a fake Chrome that is told what happened and records what it was sent.

use std::time::Duration;

use super::*;
use crate::testkit::{Peer, ok, scripted_peer};

const GUARD: Duration = Duration::from_secs(30);

/// Every command succeeds; a script registration answers with an identifier, as Chrome does.
fn answer_everything(cmd: &Value) -> Vec<Value> {
    vec![ok(
        cmd,
        &json!({"identifier": format!("script-{}", cmd["id"])}),
    )]
}

fn attached(session: Option<&str>, target: &str, kind: &str, url: &str, waiting: bool) -> Value {
    let mut params = json!({
        "targetInfo": {"targetId": target, "type": kind, "url": url},
        "waitingForDebugger": waiting,
    });
    if let Some(s) = session {
        params["sessionId"] = json!(s);
    }
    json!({"method": "Target.attachedToTarget", "params": params})
}

fn paused(session: &str, request_id: &str, url: &str) -> Value {
    json!({"method": "Fetch.requestPaused", "sessionId": session,
           "params": {"requestId": request_id, "request": {"url": url, "method": "GET"}}})
}

fn event(method: &str, session: &str, params: &Value) -> Value {
    json!({"method": method, "sessionId": session, "params": params})
}

/// Every event pushed before this call has been handled when it returns: an answer is dispatched after
/// the events that came before it.
async fn fence(cdp: &Cdp) {
    cdp.send(None, "Fence", json!({})).await.unwrap();
}

struct Rig {
    cdp: Cdp,
    peer: Peer,
    layers: Layers,
    ready: Ready,
}

fn rig_with(responder: impl FnMut(&Value) -> Vec<Value> + Send + 'static) -> Rig {
    let (cdp, peer) = scripted_peer(responder);
    let layers = Layers::new();
    layers.allow_origin_port(41234);
    let ready = install(&cdp, &layers, "P");
    Rig {
        cdp,
        peer,
        layers,
        ready,
    }
}

fn rig() -> Rig {
    rig_with(answer_everything)
}

impl Rig {
    async fn ready(&mut self) -> Result<Session, Error> {
        tokio::time::timeout(GUARD, &mut self.ready)
            .await
            .expect("the adopted page was never ready")
            .expect("the monitor was dropped")
    }

    fn methods_on(&self, session: &str) -> Vec<String> {
        self.peer
            .commands()
            .iter()
            .filter(|c| c["sessionId"] == session)
            .map(|c| c["method"].as_str().unwrap().to_owned())
            .collect()
    }

    fn done(self) {
        self.peer.finish(&self.cdp);
    }
}

// ---- the adopted page ----

#[tokio::test]
async fn the_adopted_page_gets_every_layer_in_order_and_is_resumed_last() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", true));
    let session = r.ready().await.unwrap();
    assert_eq!(session.id(), "S1");
    assert_eq!(
        r.methods_on("S1"),
        [
            "Fetch.enable",
            "Network.enable",
            "Audits.enable",
            "Runtime.enable",
            "Runtime.addBinding",
            "Page.addScriptToEvaluateOnNewDocument",
            "Page.addScriptToEvaluateOnNewDocument",
            "Page.addScriptToEvaluateOnNewDocument",
            "Emulation.setTimezoneOverride",
            "Emulation.setLocaleOverride",
            "Emulation.setEmulatedMedia",
            "Page.enable",
            "Target.setAutoAttach",
            "Page.addScriptToEvaluateOnNewDocument",
            "Runtime.runIfWaitingForDebugger",
        ]
    );
    let on = |m: &str| -> Vec<Value> {
        r.peer
            .commands_of(m)
            .into_iter()
            .filter(|c| c["sessionId"] == "S1")
            .collect()
    };
    assert_eq!(
        on("Fetch.enable")[0]["params"],
        json!({"patterns": [{"urlPattern": "*"}]})
    );
    assert_eq!(
        on("Runtime.addBinding")[0]["params"],
        json!({"name": "__wlReport"})
    );
    let scripts = on("Page.addScriptToEvaluateOnNewDocument");
    // Four separate registrations: the reporter, the WebRTC wrapper, the random shim and, after the other
    // layers, the clock (never one combined script).
    assert_eq!(scripts.len(), 4);
    assert_eq!(scripts[2]["params"]["source"], random_source(RANDOM_SEED));
    assert_eq!(
        scripts[3]["params"]["source"],
        crate::clock::clock_source(crate::world::START_UNIX_MS)
    );
    for s in &scripts {
        assert_eq!(s["params"]["runImmediately"], true);
    }
    assert_eq!(
        on("Emulation.setTimezoneOverride")[0]["params"],
        json!({"timezoneId": "UTC"})
    );
    assert_eq!(
        on("Emulation.setLocaleOverride")[0]["params"],
        json!({"locale": "en-US"})
    );
    assert_eq!(scripts[0]["params"]["source"], reporter_source());
    assert_eq!(
        scripts[1]["params"]["source"],
        rtc_wrapper_source(&std::collections::BTreeSet::new())
    );
    assert_ne!(
        scripts[0]["params"]["source"],
        scripts[1]["params"]["source"]
    );
    assert_eq!(
        on("Target.setAutoAttach")[0]["params"],
        auto_attach_params()
    );
    // The harness never turns the page's CSP off, and never creates or attaches a target itself.
    for forbidden in [
        "Page.setBypassCSP",
        "Target.createTarget",
        "Target.attachToTarget",
    ] {
        assert!(r.peer.commands_of(forbidden).is_empty(), "{forbidden}");
    }
    r.done();
}

/// The clock script follows an allowed target for as long as it is attached.
#[tokio::test]
async fn a_target_is_followed_by_the_clock_until_it_detaches() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", false));
    r.ready().await.unwrap();
    assert_eq!(r.layers.page_clock().sessions(), ["S1"]);
    r.peer
        .push(&json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "S1"}}));
    fence(&r.cdp).await;
    assert!(r.layers.page_clock().sessions().is_empty());
    // An event without a session id forgets nothing.
    r.peer
        .push(&attached(Some("S2"), "F1", "iframe", "about:blank", false));
    // Four script registrations per target: both targets are set up when the eighth arrived.
    r.peer
        .expect("Page.addScriptToEvaluateOnNewDocument", 8)
        .await;
    r.peer
        .push(&json!({"method": "Target.detachedFromTarget", "params": {}}));
    fence(&r.cdp).await;
    assert_eq!(r.layers.page_clock().sessions(), ["S2"]);
    r.done();
}

/// A detach that is handled before the set-up reaches the clock step, or in the middle of the set-up, must not
/// bring the entry back (the adversary's M1): no clock script is registered for it and the next advance is
/// clean.
#[tokio::test]
async fn a_target_that_detaches_during_its_set_up_is_not_followed_again() {
    let layers_slot: std::sync::Arc<std::sync::Mutex<Option<Layers>>> = std::sync::Arc::default();
    let slot = layers_slot.clone();
    let mut r = rig_with(move |cmd| {
        // The detach is handled while the set-up of S2 is between its steps.
        if cmd["method"] == "Page.enable"
            && cmd["sessionId"] == "S2"
            && let Some(l) = slot.lock().unwrap().as_ref()
        {
            l.page_clock().forget("S2");
        }
        answer_everything(cmd)
    });
    *layers_slot.lock().unwrap() = Some(r.layers.clone());
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", false));
    r.ready().await.unwrap();
    r.peer
        .push(&attached(Some("S2"), "F1", "iframe", "about:blank", true));
    r.peer.expect("Runtime.runIfWaitingForDebugger", 1).await;
    // S2 got its other layers and was resumed, but no clock script, and it is not followed.
    let clock_adds = r
        .peer
        .commands_of("Page.addScriptToEvaluateOnNewDocument")
        .into_iter()
        .filter(|c| c["sessionId"] == "S2")
        .count();
    assert_eq!(clock_adds, 3, "reporter, wrapper and random shim only");
    assert_eq!(r.layers.page_clock().sessions(), ["S1"]);
    // A detach handled before the attach is as good.
    r.peer
        .push(&json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "S3"}}));
    fence(&r.cdp).await;
    r.peer
        .push(&attached(Some("S3"), "F2", "iframe", "about:blank", false));
    r.peer.expect("Target.setAutoAttach", 3).await;
    fence(&r.cdp).await;
    assert_eq!(r.layers.page_clock().sessions(), ["S1"]);
    crate::clock::follow(&r.cdp, &r.layers, crate::world::START_UNIX_MS + 1)
        .await
        .unwrap();
    assert_eq!(r.layers.page_clock().sessions(), ["S1"]);
    r.done();
}

/// The clock step of a target that fails **because the target detached** is not a broken layer: nothing is
/// recorded and nothing is closed. The same failure on a target that is still attached is a `LayerSetup`
/// entry (the control).
#[tokio::test]
async fn a_clock_step_that_fails_on_a_detached_target_is_not_a_violation_and_on_an_attached_one_is()
{
    for detached in [true, false] {
        let slot: std::sync::Arc<std::sync::Mutex<Option<Layers>>> = std::sync::Arc::default();
        let s = slot.clone();
        let adds = std::sync::atomic::AtomicUsize::new(0);
        let mut r = rig_with(move |cmd| {
            let on_s2 = cmd["sessionId"] == "S2";
            if on_s2
                && cmd["method"] == "Page.addScriptToEvaluateOnNewDocument"
                && adds.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 3
            {
                // The fourth registration of S2 is the clock's.
                if detached && let Some(l) = s.lock().unwrap().as_ref() {
                    l.page_clock().forget("S2");
                }
                return vec![
                    json!({"id": cmd["id"], "error": {"code": -32001, "message": "Session with given id not found."}}),
                ];
            }
            answer_everything(cmd)
        });
        *slot.lock().unwrap() = Some(r.layers.clone());
        r.peer
            .push(&attached(Some("S1"), "P", "page", "about:blank", false));
        r.ready().await.unwrap();
        r.peer
            .push(&attached(Some("S2"), "F1", "iframe", "about:blank", false));
        // Four registrations of S2 (one is the clock): wait for the fourth to have been sent.
        r.peer
            .expect("Page.addScriptToEvaluateOnNewDocument", 8)
            .await;
        fence(&r.cdp).await;
        if detached {
            assert!(r.peer.commands_of("Target.closeTarget").is_empty());
        } else {
            r.peer.expect("Target.closeTarget", 1).await;
        }
        assert_eq!(
            r.layers.report().entries().len(),
            usize::from(!detached),
            "detached: {detached}: {:?}",
            r.layers.report().entries()
        );
        r.done();
    }
}

/// A refused target gets no clock: it is inert, and is never followed.
#[tokio::test]
async fn a_refused_target_is_not_followed_by_the_clock() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", false));
    r.ready().await.unwrap();
    r.peer.push(&attached(
        Some("S9"),
        "X",
        "page",
        "http://127.0.0.1:1/popup",
        true,
    ));
    r.peer.expect("Runtime.runIfWaitingForDebugger", 1).await;
    fence(&r.cdp).await;
    assert_eq!(r.layers.page_clock().sessions(), ["S1"]);
    r.done();
}

#[tokio::test]
async fn a_page_that_is_already_running_is_not_resumed() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", false));
    r.ready().await.unwrap();
    let methods = r.methods_on("S1");
    assert_eq!(methods.len(), 14, "{methods:?}");
    assert!(!methods.contains(&"Runtime.runIfWaitingForDebugger".to_owned()));
    r.done();
}

/// The page is handed to the test only when its last layer is on: a test that navigates earlier would
/// load a document the layers have not seen.
#[tokio::test]
async fn the_page_is_ready_only_after_the_last_command_was_answered() {
    let mut r = rig_with(|cmd| {
        if cmd["method"] == "Runtime.runIfWaitingForDebugger" {
            Vec::new() // withheld
        } else {
            answer_everything(cmd)
        }
    });
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", true));
    let resume = r.peer.expect("Runtime.runIfWaitingForDebugger", 1).await;
    assert!(
        matches!(r.ready.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "ready before the resume was answered"
    );
    r.peer.push(&ok(&resume[0], &json!({})));
    assert_eq!(r.ready().await.unwrap().id(), "S1");
    r.done();
}

#[tokio::test]
async fn the_registered_ice_ports_are_in_the_wrapper_of_a_target_attached_afterwards() {
    let mut r = rig();
    r.layers.ice_ports().allow(3478);
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", false));
    r.ready().await.unwrap();
    let scripts = r.peer.commands_of("Page.addScriptToEvaluateOnNewDocument");
    let wrapper = scripts[1]["params"]["source"].as_str().unwrap();
    assert!(wrapper.contains("var PORTS = [3478];"));
    r.done();
}

#[tokio::test]
async fn an_iframe_target_gets_the_same_layers_and_auto_attach_is_repeated_on_every_session() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", false));
    r.ready().await.unwrap();
    r.peer
        .push(&attached(Some("S2"), "F1", "iframe", "about:blank", true));
    r.peer.expect("Runtime.runIfWaitingForDebugger", 1).await;
    let methods = r.methods_on("S2");
    assert_eq!(methods.first().map(String::as_str), Some("Fetch.enable"));
    assert!(methods.contains(&"Target.setAutoAttach".to_owned()));
    assert_eq!(
        methods.last().map(String::as_str),
        Some("Runtime.runIfWaitingForDebugger")
    );
    fence(&r.cdp).await;
    assert!(r.layers.report().entries().is_empty());
    r.done();
}

// ---- every other target fails closed ----

/// A refused target is failed closed, given the wrappers in its first document, resumed (a paused popup
/// holds its opener's click open) and **not closed** (closing races with the request a paused `Fetch` holds:
/// Chrome continues it when the target goes away), in that order; it gets none of the other layers.
#[tokio::test]
async fn every_other_target_is_recorded_failed_closed_resumed_and_left_open() {
    for (kind, id, url) in [
        ("page", "P2", "http://127.0.0.1:9/"),
        ("page", "P3", "about:blank"),
        ("worker", "W1", "http://127.0.0.1:41234/w.js"),
        ("shared_worker", "W2", "http://127.0.0.1:41234/s.js"),
        ("service_worker", "W3", "http://127.0.0.1:41234/sw.js"),
        ("browser_ui", "U1", "chrome://omnibox-popup.top-chrome/"),
        ("webview", "V1", "x"),
        ("a_type_chrome_adds_later", "N1", "y"),
        ("", "E1", ""),
    ] {
        let mut r = rig();
        r.peer.push(&attached(Some("SX"), id, kind, url, true));
        // Recorded on the dispatcher before anything is sent: the round trip is all it takes.
        fence(&r.cdp).await;
        assert_eq!(
            r.layers.report().entries(),
            [Violation::UnexpectedTarget {
                kind: kind.to_owned(),
                url: url.to_owned()
            }],
            "{kind}"
        );
        r.peer.expect("Runtime.runIfWaitingForDebugger", 1).await;
        // On its own session: `Fetch.enable` (everything it asks for is failed), the binding and the two
        // scripts run in its first document at once, then the resume; no `Network.enable`, no
        // `Page.enable`, no auto-attach: it is not a target the test uses.
        assert_eq!(
            r.methods_on("SX"),
            [
                "Network.enable",
                "Runtime.enable",
                "Fetch.enable",
                "Audits.enable",
                "Runtime.addBinding",
                "Page.addScriptToEvaluateOnNewDocument",
                "Page.addScriptToEvaluateOnNewDocument",
                "Target.setAutoAttach",
                "Runtime.runIfWaitingForDebugger"
            ],
            "{kind}"
        );
        let scripts: Vec<Value> = r
            .peer
            .commands_of("Page.addScriptToEvaluateOnNewDocument")
            .into_iter()
            .map(|c| c["params"].clone())
            .collect();
        assert_eq!(
            scripts[0],
            json!({"source": reporter_source(), "runImmediately": true})
        );
        assert_eq!(
            scripts[1],
            json!({"source": rtc_wrapper_source(&std::collections::BTreeSet::new()), "runImmediately": true})
        );
        // The resume comes last, and nothing closes the target.
        let order: Vec<String> = r
            .peer
            .commands()
            .iter()
            .map(|c| c["method"].as_str().unwrap().to_owned())
            .filter(|m| m != "Fence")
            .collect();
        assert_eq!(
            order,
            [
                "Network.enable",
                "Runtime.enable",
                "Fetch.enable",
                "Audits.enable",
                "Runtime.addBinding",
                "Page.addScriptToEvaluateOnNewDocument",
                "Page.addScriptToEvaluateOnNewDocument",
                "Target.setAutoAttach",
                "Runtime.runIfWaitingForDebugger",
            ]
            .map(str::to_owned),
            "{kind}"
        );
        let msg = r.layers.report().check().unwrap_err().to_string();
        assert!(msg.contains(kind) && msg.contains(url), "{msg}");
        r.done();
    }
}

#[tokio::test]
async fn a_refused_target_that_is_not_waiting_is_not_resumed_and_one_without_a_session_is_only_closed()
 {
    let mut r = rig();
    r.peer
        .push(&attached(Some("SX"), "P2", "page", "about:blank", false));
    r.peer
        .expect("Page.addScriptToEvaluateOnNewDocument", 2)
        .await;
    assert!(
        r.peer.commands_of("Target.closeTarget").is_empty(),
        "a target that can be failed closed is not closed"
    );
    assert!(!r.methods_on("SX").is_empty());
    assert!(
        !r.methods_on("SX")
            .contains(&"Runtime.runIfWaitingForDebugger".to_owned()),
        "not waiting, nothing to resume"
    );
    r.peer
        .push(&attached(None, "P3", "page", "about:blank", true));
    let close = r.peer.expect("Target.closeTarget", 1).await;
    assert_eq!(close[0]["params"], json!({"targetId": "P3"}));
    assert!(
        close[0].get("sessionId").is_none(),
        "closed from the browser connection"
    );
    assert_eq!(
        r.peer.commands_of("Fetch.enable").len(),
        1,
        "no session, nothing to enable"
    );
    assert_eq!(r.peer.commands_of("Runtime.addBinding").len(), 1);
    assert!(
        r.peer
            .commands_of("Runtime.runIfWaitingForDebugger")
            .is_empty()
    );
    assert_eq!(r.layers.report().entries().len(), 2);
    r.done();
}

/// Everything a refused target asks for is failed, even a request to the test's own origin: the popup
/// of a click navigates to wherever the page said, and none of it may reach anybody.
#[tokio::test]
async fn every_request_of_a_refused_target_is_failed_even_to_the_test_origin() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("SX"), "P2", "page", "about:blank", true));
    r.peer.expect("Runtime.runIfWaitingForDebugger", 1).await;
    r.peer
        .push(&paused("SX", "R1", "http://127.0.0.1:41234/assets/app.js"));
    r.peer.push(&paused("SX", "R2", "http://127.0.0.1:9/other"));
    // The same URL from a session that is not refused is continued.
    r.peer
        .push(&paused("S7", "R3", "http://127.0.0.1:41234/assets/app.js"));
    let fails = r.peer.expect("Fetch.failRequest", 2).await;
    assert_eq!(fails[0]["params"]["requestId"], "R1");
    assert_eq!(fails[1]["params"]["requestId"], "R2");
    let cont = r.peer.expect("Fetch.continueRequest", 1).await;
    assert_eq!(cont[0]["params"]["requestId"], "R3");
    assert_eq!(cont[0]["sessionId"], "S7");
    let blocked = r
        .layers
        .report()
        .entries()
        .into_iter()
        .filter(|v| matches!(v, Violation::BlockedRequest { reason, .. } if reason.contains("refused target")))
        .count();
    assert_eq!(blocked, 2);
    r.done();
}

#[tokio::test]
async fn a_refused_target_with_terminal_controls_in_its_type_and_url_is_not_printed_raw() {
    let r = rig();
    r.peer.push(&attached(
        Some("S"),
        "OTHER",
        "page\u{1b}[2J",
        "x\r\u{1b}]0;t\u{7}\u{202e}",
        true,
    ));
    fence(&r.cdp).await;
    let msg = r.layers.report().check().unwrap_err().to_string();
    assert!(
        !msg.chars().any(char::is_control) && !msg.contains('\u{202e}'),
        "raw control characters from the CDP peer in the message: {msg:?}"
    );
    r.done();
}

#[tokio::test]
async fn a_second_session_for_a_target_is_recorded() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", false));
    r.ready().await.unwrap();
    r.peer
        .push(&attached(Some("S9"), "P", "page", "about:blank", false));
    fence(&r.cdp).await;
    assert!(
        r.layers
            .report()
            .entries()
            .contains(&Violation::DoubleAttach {
                target: "P".to_owned()
            })
    );
    r.done();
}

#[tokio::test]
async fn the_first_session_of_a_target_is_not_a_double_attach() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", false));
    r.ready().await.unwrap();
    r.peer
        .push(&attached(Some("S2"), "F1", "iframe", "about:blank", false));
    r.peer
        .push(&attached(Some("S3"), "F2", "iframe", "about:blank", false));
    fence(&r.cdp).await;
    assert!(r.layers.report().entries().is_empty());
    r.done();
}

// ---- a layer that cannot be enabled ----

#[tokio::test]
async fn a_layer_that_fails_on_the_adopted_page_fails_the_launch_naming_the_step_and_stops_there() {
    let mut r = rig_with(|cmd| {
        if cmd["method"] == "Network.enable" {
            vec![
                json!({"id": cmd["id"], "error": {"code": -32000, "message": "no network\u{1b}[2K"}}),
            ]
        } else {
            answer_everything(cmd)
        }
    });
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", true));
    let err = r.ready().await.unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(&err, Error::LayerSetup { step, kind, .. } if step == "Network.enable" && kind == "page"),
        "{msg}"
    );
    assert!(
        msg.contains("no network") && !msg.contains('\u{1b}'),
        "{msg:?}"
    );
    // Nothing after the failed step, and the page was not resumed.
    assert_eq!(r.methods_on("S1"), ["Fetch.enable", "Network.enable"]);
    r.done();
}

#[tokio::test]
async fn a_failed_resume_of_the_adopted_page_is_a_setup_failure_too() {
    let mut r = rig_with(|cmd| {
        if cmd["method"] == "Runtime.runIfWaitingForDebugger" {
            vec![json!({"id": cmd["id"], "error": {"code": -1, "message": "gone"}})]
        } else {
            answer_everything(cmd)
        }
    });
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", true));
    let err = r.ready().await.unwrap_err();
    assert!(
        matches!(&err, Error::LayerSetup { step, .. } if step == "Runtime.runIfWaitingForDebugger"),
        "{err}"
    );
    r.done();
}

#[tokio::test]
async fn an_attach_event_for_the_adopted_page_without_a_session_id_fails_the_launch() {
    let mut r = rig();
    r.peer
        .push(&attached(None, "P", "page", "about:blank", false));
    let err = r.ready().await.unwrap_err();
    assert!(
        matches!(&err, Error::LayerSetup { cause, .. } if cause.contains("sessionId")),
        "{err}"
    );
    r.done();
}

#[tokio::test]
async fn a_layer_that_fails_on_an_iframe_is_recorded_and_the_iframe_is_closed() {
    let mut r = rig_with(|cmd| {
        if cmd["method"] == "Fetch.enable" && cmd["sessionId"] == "S2" {
            vec![json!({"id": cmd["id"], "error": {"code": -1, "message": "no fetch"}})]
        } else {
            answer_everything(cmd)
        }
    });
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", false));
    r.ready().await.unwrap();
    r.peer
        .push(&attached(Some("S2"), "F1", "iframe", "about:blank", true));
    let close = r.peer.expect("Target.closeTarget", 1).await;
    assert_eq!(close[0]["params"], json!({"targetId": "F1"}));
    let entries = r.layers.report().entries();
    assert!(
        matches!(entries.as_slice(), [Violation::LayerSetup { kind, detail }]
            if kind == "iframe" && detail.contains("Fetch.enable") && detail.contains("no fetch")),
        "{entries:?}"
    );
    assert!(
        r.peer
            .commands_of("Runtime.runIfWaitingForDebugger")
            .is_empty()
    );
    r.done();
}

#[tokio::test]
async fn an_iframe_attach_without_a_session_id_is_recorded_and_closed() {
    let mut r = rig();
    r.peer
        .push(&attached(None, "F1", "iframe", "about:blank", true));
    r.peer.expect("Target.closeTarget", 1).await;
    assert!(matches!(
        r.layers.report().entries().as_slice(),
        [Violation::LayerSetup { .. }]
    ));
    r.done();
}

#[tokio::test]
async fn a_closed_connection_before_the_page_is_ready_drops_the_receiver() {
    let r = rig();
    r.cdp.shutdown();
    let Rig {
        ready, peer, cdp, ..
    } = r;
    assert!(ready.await.is_err(), "the sender must go with the handlers");
    peer.finish(&cdp);
}

// ---- requests ----

#[tokio::test]
async fn a_request_to_the_test_origin_is_continued_on_its_own_session() {
    let mut r = rig();
    r.peer
        .push(&paused("S7", "R1", "http://127.0.0.1:41234/assets/app.js"));
    let cmds = r.peer.expect("Fetch.continueRequest", 1).await;
    assert_eq!(cmds[0]["params"], json!({"requestId": "R1"}));
    assert_eq!(cmds[0]["sessionId"], "S7");
    assert!(r.peer.commands_of("Fetch.failRequest").is_empty());
    assert!(r.layers.report().entries().is_empty());
    r.done();
}

#[tokio::test]
async fn every_request_to_anything_else_is_failed_blocked_by_client_and_recorded() {
    let hostile = [
        "http://127.0.0.2:41234/ip.png",
        "http://127.0.0.1:41235/other-port",
        "http://foreign.test/name.png",
        "https://127.0.0.1:41234/",
        "http://127.0.0.1:41234@127.0.0.2/",
        "file:///etc/passwd",
        "ftp://127.0.0.1:41234/",
        "chrome://settings/",
        "about:config",
    ];
    let mut r = rig();
    for (i, url) in hostile.iter().enumerate() {
        r.peer.push(&paused("S7", &format!("R{i}"), url));
    }
    let fails = r.peer.expect("Fetch.failRequest", hostile.len()).await;
    for (i, f) in fails.iter().enumerate() {
        assert_eq!(
            f["params"],
            json!({"requestId": format!("R{i}"), "errorReason": "BlockedByClient"})
        );
        assert_eq!(f["sessionId"], "S7");
    }
    assert!(r.peer.commands_of("Fetch.continueRequest").is_empty());
    let recorded: Vec<String> = r
        .layers
        .report()
        .entries()
        .iter()
        .map(|v| match v {
            Violation::BlockedRequest { url, .. } => url.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(recorded, hostile);
    r.done();
}

#[tokio::test]
async fn data_and_blob_requests_are_continued_and_not_recorded() {
    let mut r = rig();
    r.peer
        .push(&paused("S7", "R1", "data:image/png;base64,AAAA"));
    r.peer
        .push(&paused("S7", "R2", "blob:http://127.0.0.1:41234/x"));
    let cmds = r.peer.expect("Fetch.continueRequest", 2).await;
    assert_eq!(cmds.len(), 2);
    assert!(r.layers.report().entries().is_empty());
    r.done();
}

#[tokio::test]
async fn the_origin_port_is_read_at_the_time_of_the_request() {
    let mut r = rig();
    r.layers.allow_origin_port(50000);
    r.peer
        .push(&paused("S7", "R1", "http://127.0.0.1:41234/old-port"));
    r.peer
        .push(&paused("S7", "R2", "http://127.0.0.1:50000/new-port"));
    r.peer.expect("Fetch.failRequest", 1).await;
    r.peer.expect("Fetch.continueRequest", 1).await;
    assert_eq!(r.layers.report().entries().len(), 1);
    r.done();
}

#[tokio::test]
async fn a_blocked_url_with_terminal_controls_is_recorded_escaped() {
    let mut r = rig();
    r.peer.push(&paused(
        "S7",
        "R1",
        "http://evil.test/\u{1b}]0;x\u{7}\u{202e}",
    ));
    r.peer.expect("Fetch.failRequest", 1).await;
    let msg = r.layers.report().check().unwrap_err().to_string();
    assert!(
        !msg.chars().any(char::is_control) && !msg.contains('\u{202e}'),
        "{msg:?}"
    );
    r.done();
}

// ---- WebSockets, windows, the page's reports ----

#[tokio::test]
async fn a_websocket_is_recorded_unless_it_is_the_test_origins() {
    let r = rig();
    for url in [
        "ws://127.0.0.1:41234/api/live",
        "ws://127.0.0.1:41235/other-port",
        "ws://127.0.0.2:41234/foreign",
        "wss://127.0.0.1:41234/",
    ] {
        r.peer.push(&event(
            "Network.webSocketCreated",
            "S1",
            &json!({"requestId": "1", "url": url}),
        ));
    }
    fence(&r.cdp).await;
    let recorded: Vec<String> = r
        .layers
        .report()
        .entries()
        .iter()
        .map(|v| match v {
            Violation::UnexpectedWebSocket { url } => url.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        recorded,
        [
            "ws://127.0.0.1:41235/other-port",
            "ws://127.0.0.2:41234/foreign",
            "wss://127.0.0.1:41234/"
        ]
    );
    r.done();
}

#[tokio::test]
async fn every_window_open_is_a_violation_whether_or_not_a_gesture_came_with_it() {
    let r = rig();
    for gesture in [true, false] {
        r.peer.push(&event(
            "Page.windowOpen",
            "S1",
            &json!({"url": "http://127.0.0.1:9/", "windowName": "", "windowFeatures": [], "userGesture": gesture}),
        ));
    }
    fence(&r.cdp).await;
    assert_eq!(
        r.layers.report().entries(),
        [
            Violation::WindowOpen {
                url: "http://127.0.0.1:9/".to_owned()
            },
            Violation::WindowOpen {
                url: "http://127.0.0.1:9/".to_owned()
            }
        ]
    );
    r.done();
}

fn binding(name: &str, payload: &str) -> Value {
    event(
        "Runtime.bindingCalled",
        "S1",
        &json!({"name": name, "payload": payload, "executionContextId": 1}),
    )
}

#[tokio::test]
async fn the_pages_reports_become_entries_and_anything_else_is_an_unreadable_report() {
    let r = rig();
    let long = "z".repeat(5000);
    for (name, payload) in [
        (
            "__wlReport",
            r#"{"k":"csp","d":"connect-src","u":"ws://127.0.0.1:9/"}"#.to_owned(),
        ),
        (
            "__wlReport",
            r#"{"k":"rtc","m":"wl: ice stun:127.0.0.2:3478"}"#.to_owned(),
        ),
        (
            "__wlReport",
            r#"{"k":"link","r":"preconnect","u":"https://127.0.0.1:9"}"#.to_owned(),
        ),
        ("__wlReport", "not json".to_owned()),
        ("__wlReport", r#"{"k":"other"}"#.to_owned()),
        ("__wlReport", "{}".to_owned()),
        ("__wlReport", "[1,2]".to_owned()),
        ("__wlReport", long),
        ("somethingElse", r#"{"k":"csp","d":"x","u":"y"}"#.to_owned()),
    ] {
        r.peer.push(&binding(name, &payload));
    }
    fence(&r.cdp).await;
    let e = r.layers.report().entries();
    assert_eq!(
        e[0],
        Violation::Csp {
            directive: "connect-src".to_owned(),
            blocked: "ws://127.0.0.1:9/".to_owned()
        }
    );
    assert_eq!(
        e[1],
        Violation::WebRtc {
            detail: "wl: ice stun:127.0.0.2:3478".to_owned()
        }
    );
    assert_eq!(
        e[2],
        Violation::SpeculativeLink {
            rel: "preconnect".to_owned(),
            url: "https://127.0.0.1:9".to_owned()
        }
    );
    assert_eq!(e.len(), 9);
    for (i, v) in e.iter().enumerate().skip(3) {
        assert!(matches!(v, Violation::BadReport { .. }), "{i}: {v:?}");
    }
    // The long payload is cut, the page cannot grow a message without bound.
    match &e[7] {
        Violation::BadReport { payload } => assert!(payload.len() < 400, "{}", payload.len()),
        other => panic!("{other:?}"),
    }
    r.done();
}

#[tokio::test]
async fn a_page_report_with_terminal_controls_is_escaped() {
    let r = rig();
    r.peer.push(&binding(
        "__wlReport",
        r#"{"k":"csp","d":"a\u001b[2Kb\u202e","u":"x\r"}"#,
    ));
    fence(&r.cdp).await;
    let msg = r.layers.report().check().unwrap_err().to_string();
    assert!(
        !msg.chars().any(char::is_control) && !msg.contains('\u{202e}'),
        "{msg:?}"
    );
    r.done();
}

/// The wrapper that runs in a refused target's first document is built from the registered ICE ports like
/// every other one.
#[tokio::test]
async fn the_wrapper_of_a_refused_target_has_the_registered_ice_ports() {
    let mut r = rig();
    r.layers.ice_ports().allow(3478);
    r.peer
        .push(&attached(Some("SX"), "P2", "page", "about:blank", true));
    r.peer
        .expect("Page.addScriptToEvaluateOnNewDocument", 2)
        .await;
    let scripts = r.peer.commands_of("Page.addScriptToEvaluateOnNewDocument");
    assert!(
        scripts[1]["params"]["source"]
            .as_str()
            .unwrap()
            .contains("var PORTS = [3478];")
    );
    r.done();
}

#[path = "monitor_adv470_tests.rs"]
mod adv470;

#[path = "monitor_adv470_r2_tests.rs"]
mod adv470r2;

#[path = "monitor_inflight_tests.rs"]
mod inflight;

// ---- round 3: the browser-side signals ----

fn issue_event(code: &str, details: &Value) -> Value {
    event(
        "Audits.issueAdded",
        "S1",
        &json!({"issue": {"code": code, "details": details}}),
    )
}

#[tokio::test]
async fn a_csp_issue_is_recorded_from_the_browser_and_nothing_else_is() {
    let r = rig();
    let csp = |only: bool| {
        json!({"contentSecurityPolicyIssueDetails": {
            "violatedDirective": "connect-src", "blockedURL": "ws://127.0.0.1:9/", "isReportOnly": only}})
    };
    r.peer
        .push(&issue_event("ContentSecurityPolicyIssue", &csp(false)));
    // A report-only policy, another kind of issue, and an issue without details are not violations.
    r.peer
        .push(&issue_event("ContentSecurityPolicyIssue", &csp(true)));
    r.peer.push(&issue_event("MixedContentIssue", &json!({})));
    r.peer.push(&event(
        "Audits.issueAdded",
        "S1",
        &json!({"issue": {"code": "ContentSecurityPolicyIssue"}}),
    ));
    r.peer.push(&event("Audits.issueAdded", "S1", &json!({})));
    fence(&r.cdp).await;
    assert_eq!(
        r.layers.report().entries(),
        [Violation::CspIssue {
            directive: "connect-src".to_owned(),
            blocked: "ws://127.0.0.1:9/".to_owned()
        }]
    );
    r.done();
}

#[tokio::test]
async fn every_webtransport_is_a_violation_whatever_its_url() {
    let r = rig();
    for url in ["https://127.0.0.1:1/wt", "https://127.0.0.1:41234/wt", ""] {
        r.peer.push(&event(
            "Network.webTransportCreated",
            "S1",
            &json!({"transportId": "t", "url": url}),
        ));
    }
    fence(&r.cdp).await;
    assert_eq!(r.layers.report().entries().len(), 3);
    assert!(
        matches!(&r.layers.report().entries()[0], Violation::WebTransport { url } if url == "https://127.0.0.1:1/wt")
    );
    r.done();
}

#[tokio::test]
async fn a_javascript_dialog_is_accepted_on_its_own_session() {
    let mut r = rig();
    r.peer.push(&event(
        "Page.javascriptDialogOpening",
        "S9",
        &json!({"type": "beforeunload"}),
    ));
    let cmds = r.peer.expect("Page.handleJavaScriptDialog", 1).await;
    assert_eq!(cmds[0]["sessionId"], "S9");
    assert_eq!(cmds[0]["params"], json!({"accept": true}));
    r.done();
}

#[tokio::test]
async fn the_forbidden_api_and_failed_report_payloads_are_entries() {
    let r = rig();
    r.peer
        .push(&binding("__wlReport", r#"{"k":"api","m":"WebTransport"}"#));
    r.peer
        .push(&binding("__wlReport", r#"{"k":"report-failed"}"#));
    fence(&r.cdp).await;
    let e = r.layers.report().entries();
    assert_eq!(
        e[0],
        Violation::ForbiddenApi {
            name: "WebTransport".to_owned()
        }
    );
    assert!(
        matches!(&e[1], Violation::BadReport { payload } if payload.contains("report-failed")),
        "{e:?}"
    );
    r.done();
}

// ---- round 5: a target that cannot be held inert kills Chrome at once ----

/// A rig whose layers have a killer that notes how many entries the report held when it ran (the violation
/// must be recorded **before** the kill) and wakes the test.
struct KillRig {
    cdp: Cdp,
    peer: Peer,
    layers: Layers,
    kills: tokio::sync::mpsc::UnboundedReceiver<usize>,
}

fn kill_rig(responder: impl FnMut(&Value) -> Vec<Value> + Send + 'static) -> KillRig {
    let (cdp, peer) = scripted_peer(responder);
    let layers = Layers::new();
    layers.allow_origin_port(41234);
    let (tx, kills) = tokio::sync::mpsc::unbounded_channel();
    let seen = layers.clone();
    layers.set_killer(Arc::new(move || {
        let _woken = tx.send(seen.report().entries().len());
    }));
    let _ready = install(&cdp, &layers, "P");
    KillRig {
        cdp,
        peer,
        layers,
        kills,
    }
}

impl KillRig {
    async fn kill(&mut self) -> usize {
        tokio::time::timeout(GUARD, self.kills.recv())
            .await
            .expect("Chrome was not killed")
            .expect("the killer was dropped")
    }
}

fn errors(cmd: &Value, message: &str) -> Vec<Value> {
    vec![json!({"id": cmd["id"], "error": {"code": -32601, "message": message}})]
}

/// A worker whose `Fetch.enable` fails cannot be failed closed: it is listed not inert and Chrome is killed,
/// with its `LayerSetup` entry already in the report.
#[tokio::test]
async fn a_worker_whose_fetch_enable_fails_is_listed_not_inert_and_chrome_is_killed_after_the_violation()
 {
    let mut r = kill_rig(|cmd| {
        if cmd["method"] == "Fetch.enable" && cmd["sessionId"] == "WS" {
            errors(cmd, "'Fetch.enable' wasn't found")
        } else {
            answer_everything(cmd)
        }
    });
    r.peer
        .push(&attached(Some("WS"), "W1", "worker", "blob:x", true));
    let entries_at_kill = r.kill().await;
    assert_eq!(
        entries_at_kill, 2,
        "the violations are recorded before the kill"
    );
    let entries = r.layers.report().entries();
    assert!(matches!(&entries[0], Violation::UnexpectedTarget { kind, .. } if kind == "worker"));
    assert!(
        matches!(&entries[1], Violation::LayerSetup { kind, detail } if kind == "worker" && detail.contains("Fetch.enable"))
    );
    assert_eq!(r.layers.uninert().len(), 1);
    // Nothing was resumed: the worker stays paused until the kill.
    assert!(
        r.peer
            .commands_of("Runtime.runIfWaitingForDebugger")
            .is_empty()
    );
    r.peer.finish(&r.cdp);
}

/// A page whose step fails but whose close works is held inert (closed): not listed, no kill.
#[tokio::test]
async fn a_page_whose_step_fails_but_whose_close_succeeds_is_not_listed_and_does_not_kill() {
    let mut r = kill_rig(|cmd| {
        if cmd["method"] == "Fetch.enable" && cmd["sessionId"] == "PS" {
            errors(cmd, "nope")
        } else {
            answer_everything(cmd)
        }
    });
    r.peer
        .push(&attached(Some("PS"), "P2", "page", "about:blank", true));
    r.peer.expect("Target.closeTarget", 1).await;
    fence(&r.cdp).await;
    assert!(r.layers.uninert().is_empty());
    assert!(
        r.kills.try_recv().is_err(),
        "Chrome was killed for a page that could be closed"
    );
    assert!(
        r.layers
            .report()
            .entries()
            .iter()
            .any(|v| matches!(v, Violation::LayerSetup { kind, .. } if kind == "page")),
        "{:?}",
        r.layers.report().entries()
    );
    r.peer.finish(&r.cdp);
}

/// A close that errors means the target cannot be held inert: a `LayerSetup` of kind `target` first, then
/// the listing and the kill. (A target without a session is only closed.)
#[tokio::test]
async fn a_close_that_errors_records_a_target_layer_setup_then_lists_the_target_and_kills() {
    let mut r = kill_rig(|cmd| {
        if cmd["method"] == "Target.closeTarget" {
            vec![
                json!({"id": cmd["id"], "error": {"code": -32602, "message": "Specified target doesn't support closing"}}),
            ]
        } else {
            answer_everything(cmd)
        }
    });
    r.peer.push(&attached(None, "W2", "worker", "blob:y", true));
    let entries_at_kill = r.kill().await;
    assert_eq!(
        entries_at_kill, 2,
        "UnexpectedTarget and the close's LayerSetup, before the kill"
    );
    let entries = r.layers.report().entries();
    assert!(
        matches!(&entries[1], Violation::LayerSetup { kind, detail } if kind == "target" && detail.contains("doesn't support closing")),
        "{entries:?}"
    );
    assert_eq!(r.layers.uninert().len(), 1);
    r.peer.finish(&r.cdp);
}

/// A close that works kills nothing.
#[tokio::test]
async fn a_close_that_works_lists_nothing_and_kills_nothing() {
    let mut r = kill_rig(answer_everything);
    r.peer.push(&attached(None, "W3", "worker", "blob:z", true));
    r.peer.expect("Target.closeTarget", 1).await;
    fence(&r.cdp).await;
    assert!(r.layers.uninert().is_empty());
    assert!(r.kills.try_recv().is_err());
    r.peer.finish(&r.cdp);
}

fn created(target: &str, kind: &str, url: &str) -> Value {
    json!({"method": "Target.targetCreated", "params": {
        "targetInfo": {"targetId": target, "type": kind, "url": url}}})
}

/// A worker that is announced and never attached is still a violation.
#[tokio::test]
async fn a_worker_that_is_created_and_never_attached_is_recorded() {
    let r = rig();
    for (id, kind) in [
        ("W1", "worker"),
        ("W2", "shared_worker"),
        ("W3", "service_worker"),
        ("W4", "a_type_chrome_adds_later"),
    ] {
        r.peer.push(&created(id, kind, "blob:x"));
    }
    fence(&r.cdp).await;
    let kinds: Vec<String> = r
        .layers
        .report()
        .entries()
        .iter()
        .map(|v| match v {
            Violation::UnexpectedTarget { kind, .. } => kind.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "worker",
            "shared_worker",
            "service_worker",
            "a_type_chrome_adds_later"
        ]
    );
    r.done();
}

/// Pages, iframes and the types Chrome starts with are not recorded from `targetCreated` (pages and iframes
/// are judged when they attach), and a worker that is created **and** attached is one entry.
#[tokio::test]
async fn created_pages_iframes_and_chromes_own_types_are_not_recorded_and_created_then_attached_is_one_entry()
 {
    let r = rig();
    for (id, kind) in [
        ("P", "page"),
        ("P9", "page"),
        ("F1", "iframe"),
        ("U", "browser_ui"),
        ("B", "browser"),
        ("T", "tab"),
    ] {
        r.peer.push(&created(id, kind, "about:blank"));
    }
    fence(&r.cdp).await;
    assert_eq!(r.layers.report().entries(), []);
    r.peer.push(&created("W1", "worker", "blob:x"));
    r.peer
        .push(&attached(Some("WS"), "W1", "worker", "blob:x", true));
    fence(&r.cdp).await;
    let entries: Vec<_> = r
        .layers
        .report()
        .entries()
        .into_iter()
        .filter(|v| matches!(v, Violation::UnexpectedTarget { .. }))
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    r.done();
}

/// The same worker attached first and announced after is one entry too.
#[tokio::test]
async fn attached_then_created_is_one_entry() {
    let r = rig();
    r.peer
        .push(&attached(Some("WS"), "W1", "worker", "blob:x", true));
    r.peer.push(&created("W1", "worker", "blob:x"));
    fence(&r.cdp).await;
    let n = r
        .layers
        .report()
        .entries()
        .iter()
        .filter(|v| matches!(v, Violation::UnexpectedTarget { .. }))
        .count();
    assert_eq!(n, 1);
    r.done();
}

/// Round 6: a worker that is announced and never attached cannot be held by the harness, so the violation is
/// recorded **first** and Chrome is killed **at once**; a navigation of its page can then release nothing.
#[tokio::test]
async fn a_refused_worker_that_is_only_announced_is_recorded_then_chrome_is_killed() {
    let mut r = kill_rig(answer_everything);
    r.peer.push(&created("W1", "worker", "blob:x"));
    let entries_at_kill = r.kill().await;
    assert_eq!(
        entries_at_kill, 1,
        "the violation is in the report when the kill runs"
    );
    assert!(
        matches!(&r.layers.report().entries()[0], Violation::UnexpectedTarget { kind, .. } if kind == "worker")
    );
    assert_eq!(r.layers.uninert().len(), 1);
    r.peer.finish(&r.cdp);
}

/// Every worker type kills when announced; another refused type (a prerender is `other`) is recorded and
/// left to its attach.
#[tokio::test]
async fn every_announced_worker_type_kills_and_another_refused_type_does_not() {
    for (kind, kills) in [
        ("worker", true),
        ("shared_worker", true),
        ("service_worker", true),
        ("other", false),
        ("a_type_chrome_adds_later", false),
    ] {
        let mut r = kill_rig(answer_everything);
        r.peer.push(&created("T1", kind, "x"));
        fence(&r.cdp).await;
        assert_eq!(r.kills.try_recv().is_ok(), kills, "{kind}");
        assert_eq!(
            r.layers.report().entries().len(),
            1,
            "{kind}: recorded either way"
        );
        r.peer.finish(&r.cdp);
    }
}

/// Pages, iframes and Chrome's own types announced are not refused: no kill.
#[tokio::test]
async fn announced_pages_iframes_and_chromes_own_types_do_not_kill() {
    let mut r = kill_rig(answer_everything);
    for (id, kind) in [
        ("P", "page"),
        ("F", "iframe"),
        ("U", "browser_ui"),
        ("B", "browser"),
        ("T", "tab"),
    ] {
        r.peer.push(&created(id, kind, "about:blank"));
    }
    fence(&r.cdp).await;
    assert!(r.kills.try_recv().is_err());
    assert!(r.layers.uninert().is_empty());
    r.peer.finish(&r.cdp);
}
