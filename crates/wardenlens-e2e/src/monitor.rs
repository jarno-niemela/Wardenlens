//! The no-network layers, as handlers on the dispatcher task (ADR 0011 section 3). Every handler records
//! what it saw in the [`Report`](crate::Report) **before it returns** and `tokio::spawn`s whatever has
//! to be sent, so (a) nothing a test does can deadlock on it (a popup paused until the harness resumes
//! it holds `Input.dispatchMouseEvent` open, #469), and (b) once the answer to any command has arrived,
//! everything Chrome sent before it has been recorded.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::cdp::{Cdp, Event};
use crate::error::Error;
use crate::layers::Layers;
use crate::policy::{Verdict, judge_request, judge_websocket, target_allowed};
use crate::report::{Violation, peer_text};
use crate::scripts::{BINDING, reporter_source, rtc_wrapper_source};
use crate::session::Session;
use crate::targets::auto_attach_params;

/// The result for the adopted page: its session once every layer is on, or why that failed.
pub(crate) type Ready = oneshot::Receiver<Result<Session, Error>>;

struct Monitor {
    cdp: Cdp,
    layers: Layers,
    adopted: String,
    /// Targets that already have a session: exactly one per target.
    attached: Mutex<HashSet<String>>,
    /// The sessions of refused targets: every request they make is failed, whatever its URL.
    refused: Mutex<HashSet<String>>,
    ready: Mutex<Option<oneshot::Sender<Result<Session, Error>>>>,
}

/// Registers every layer's handler on `cdp` and returns the receiver of the adopted page's session.
/// Call before `Target.setAutoAttach`: the events of the targets that already exist follow it at once.
pub(crate) fn install(cdp: &Cdp, layers: &Layers, adopted: &str) -> Ready {
    let (tx, rx) = oneshot::channel();
    let monitor = Arc::new(Monitor {
        cdp: cdp.clone(),
        layers: layers.clone(),
        adopted: adopted.to_owned(),
        attached: Mutex::new(HashSet::new()),
        refused: Mutex::new(HashSet::new()),
        ready: Mutex::new(Some(tx)),
    });
    let m = monitor.clone();
    cdp.on_event("Target.attachedToTarget", move |ev| m.attached(ev));
    let m = monitor.clone();
    cdp.on_event("Fetch.requestPaused", move |ev| m.request_paused(ev));
    let m = monitor.clone();
    cdp.on_event("Network.webSocketCreated", move |ev| m.websocket(ev));
    let m = monitor.clone();
    cdp.on_event("Page.windowOpen", move |ev| m.window_open(ev));
    let m = monitor;
    cdp.on_event("Runtime.bindingCalled", move |ev| m.binding(ev));
    rx
}

fn text<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    let mut at = v;
    for key in path {
        match at.get(key) {
            Some(next) => at = next,
            None => return "",
        }
    }
    at.as_str().unwrap_or("")
}

impl Monitor {
    // ---- targets (item 7) ----

    fn attached(self: &Arc<Self>, ev: &Event) {
        let target_id = text(&ev.params, &["targetInfo", "targetId"]).to_owned();
        let kind = text(&ev.params, &["targetInfo", "type"]).to_owned();
        let url = text(&ev.params, &["targetInfo", "url"]);
        let waiting = ev.params.get("waitingForDebugger").and_then(Value::as_bool) == Some(true);
        let session = ev.params.get("sessionId").and_then(Value::as_str);

        let first = self
            .attached
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(target_id.clone());
        if !first {
            self.layers.report().add(Violation::DoubleAttach {
                target: peer_text(&target_id),
            });
        }
        if !target_allowed(&kind, &target_id, &self.adopted) {
            // The entry is made here, before anything is sent.
            self.layers.report().add(Violation::UnexpectedTarget {
                kind: peer_text(&kind),
                url: peer_text(url),
            });
            self.refuse(target_id, session.map(str::to_owned), waiting);
            return;
        }
        let Some(session) = session.map(str::to_owned) else {
            self.setup_failed(
                &target_id,
                &kind,
                "Target.attachedToTarget".to_owned(),
                "the event has no sessionId",
            );
            return;
        };
        let me = self.clone();
        tokio::spawn(async move {
            me.set_up(target_id, kind, session, waiting).await;
        });
    }

    /// The layers on one attached, allowed target, in the order of ADR 0011 section 3 item 7 (c): every
    /// layer first, `Runtime.runIfWaitingForDebugger` last, so nothing of the target runs unobserved.
    async fn set_up(&self, target_id: String, kind: String, session: String, waiting: bool) {
        let ports = self.layers.ice_ports().snapshot();
        let steps: [(&str, Value); 8] = [
            (
                "Fetch.enable",
                json!({ "patterns": [{ "urlPattern": "*" }] }),
            ),
            ("Network.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Runtime.addBinding", json!({ "name": BINDING })),
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": reporter_source() }),
            ),
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": rtc_wrapper_source(&ports) }),
            ),
            ("Page.enable", json!({})),
            ("Target.setAutoAttach", auto_attach_params()),
        ];
        for (method, params) in steps {
            if let Err(e) = self.cdp.send(Some(&session), method, params).await {
                self.setup_failed(&target_id, &kind, method.to_owned(), &e.to_string());
                return;
            }
        }
        if waiting
            && let Err(e) = self
                .cdp
                .send(Some(&session), "Runtime.runIfWaitingForDebugger", json!({}))
                .await
        {
            self.setup_failed(
                &target_id,
                &kind,
                "Runtime.runIfWaitingForDebugger".to_owned(),
                &e.to_string(),
            );
            return;
        }
        if target_id == self.adopted {
            self.finish(Ok(Session::new(self.cdp.clone(), session)));
        }
    }

    fn setup_failed(&self, target_id: &str, kind: &str, step: String, cause: &str) {
        if target_id == self.adopted {
            self.finish(Err(Error::LayerSetup {
                step,
                kind: peer_text(kind),
                cause: peer_text(cause),
            }));
            return;
        }
        self.layers.report().add(Violation::LayerSetup {
            kind: peer_text(kind),
            detail: format!("{step}: {}", peer_text(cause)),
        });
        self.close_target(target_id.to_owned());
    }

    fn finish(&self, result: Result<Session, Error>) {
        let sender = self
            .ready
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(tx) = sender {
            // The launch gave up waiting: nobody is left to tell.
            let _gone = tx.send(result);
        }
    }

    /// A refused target is **failed closed, then resumed, then closed** (#469 asked for a close instead of
    /// a resume; measured, that is not enough on its own, see below):
    ///
    /// - Every request of its session is failed (`Fetch.enable`, and the session is in `refused`), so the
    ///   navigation of a popup to another loopback port reaches nobody. Closing it without `Fetch`
    ///   measured one connection to the other listener: the navigation that Chrome holds while the target
    ///   waits for the debugger is released by the close.
    /// - It is resumed, because a `window.open` inside a click handler is synchronous in the opener and
    ///   waits for the popup: a paused popup holds the opener's `Input.dispatchMouseEvent` open for as long
    ///   as it stays paused, even after `Target.closeTarget` answered `success`.
    /// - Then it is closed.
    ///
    /// All of it runs in a task, so the dispatcher is free to handle the events that this very sequence
    /// causes.
    fn refuse(self: &Arc<Self>, target_id: String, session: Option<String>, waiting: bool) {
        let Some(session) = session else {
            self.close_target(target_id);
            return;
        };
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.clone());
        let me = self.clone();
        tokio::spawn(async move {
            let ports = me.layers.ice_ports().snapshot();
            // Each step is best effort: the target may be gone already, and the violation is recorded.
            // The first document of the popup is reachable from its opener (`w.RTCPeerConnection`), and
            // the opener's script runs as soon as the popup is resumed: the wrapper and the reporter are
            // run in that document **now**, before the resume, or a connection built through it would
            // be an unwrapped one (measured: one datagram to the foreign stand-in).
            let steps: [(&str, Value); 5] = [
                (
                    "Fetch.enable",
                    json!({ "patterns": [{ "urlPattern": "*" }] }),
                ),
                ("Runtime.enable", json!({})),
                ("Runtime.addBinding", json!({ "name": BINDING })),
                (
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": reporter_source(), "runImmediately": true }),
                ),
                (
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": rtc_wrapper_source(&ports), "runImmediately": true }),
                ),
            ];
            for (method, params) in steps {
                let _answer = me.cdp.send(Some(&session), method, params).await;
            }
            if waiting {
                let _resumed = me
                    .cdp
                    .send(Some(&session), "Runtime.runIfWaitingForDebugger", json!({}))
                    .await;
            }
            let _closed = me
                .cdp
                .send(None, "Target.closeTarget", json!({ "targetId": target_id }))
                .await;
        });
    }

    /// `Target.closeTarget` instead of a resume. A refusal (a worker cannot be closed) leaves the target
    /// paused at start, which is inert; the violation is already recorded.
    fn close_target(&self, target_id: String) {
        let cdp = self.cdp.clone();
        tokio::spawn(async move {
            let _answer = cdp
                .send(None, "Target.closeTarget", json!({ "targetId": target_id }))
                .await;
        });
    }

    // ---- requests (item 3) ----

    fn request_paused(&self, ev: &Event) {
        let url = text(&ev.params, &["request", "url"]);
        let request_id = text(&ev.params, &["requestId"]).to_owned();
        let Some(session) = ev.session_id.clone() else {
            return;
        };
        let refused = self
            .refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&session);
        let verdict = if refused {
            Verdict::Refuse("a request of a refused target".to_owned())
        } else {
            judge_request(url, self.layers.origin_port())
        };
        let (method, params) = match verdict {
            Verdict::Allow => ("Fetch.continueRequest", json!({ "requestId": request_id })),
            Verdict::Refuse(reason) => {
                self.layers.report().add(Violation::BlockedRequest {
                    url: peer_text(url),
                    reason,
                });
                (
                    "Fetch.failRequest",
                    json!({ "requestId": request_id, "errorReason": "BlockedByClient" }),
                )
            }
        };
        let cdp = self.cdp.clone();
        tokio::spawn(async move {
            // The request may be gone already (the page navigated away); nothing to do then.
            let _answer = cdp.send(Some(&session), method, params).await;
        });
    }

    // ---- WebSockets, windows and the page's reports (items 4, 6, 7 (c), 8) ----

    fn websocket(&self, ev: &Event) {
        let url = text(&ev.params, &["url"]);
        if let Verdict::Refuse(_) = judge_websocket(url, self.layers.origin_port()) {
            self.layers.report().add(Violation::UnexpectedWebSocket {
                url: peer_text(url),
            });
        }
    }

    fn window_open(&self, ev: &Event) {
        self.layers.report().add(Violation::WindowOpen {
            url: peer_text(text(&ev.params, &["url"])),
        });
    }

    fn binding(&self, ev: &Event) {
        let payload = text(&ev.params, &["payload"]);
        let bad = || Violation::BadReport {
            payload: peer_text(payload),
        };
        let violation = if text(&ev.params, &["name"]) == BINDING {
            match serde_json::from_str::<Value>(payload) {
                Ok(v) => match text(&v, &["k"]) {
                    "csp" => Violation::Csp {
                        directive: peer_text(text(&v, &["d"])),
                        blocked: peer_text(text(&v, &["u"])),
                    },
                    "rtc" => Violation::WebRtc {
                        detail: peer_text(text(&v, &["m"])),
                    },
                    _ => bad(),
                },
                Err(_) => bad(),
            }
        } else {
            bad()
        };
        self.layers.report().add(violation);
    }
}

#[cfg(test)]
#[path = "monitor_tests.rs"]
mod tests;
