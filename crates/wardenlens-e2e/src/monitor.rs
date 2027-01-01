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
use crate::clock::{RANDOM_SEED, random_source};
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
    /// The targets whose refusal is already in the report: a worker is announced by `targetCreated` and
    /// then attached, and is one entry.
    recorded: Mutex<HashSet<String>>,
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
        recorded: Mutex::new(HashSet::new()),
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
    let m = monitor.clone();
    cdp.on_event("Page.javascriptDialogOpening", move |ev| m.dialog(ev));
    let m = monitor.clone();
    cdp.on_event("Audits.issueAdded", move |ev| m.issue(ev));
    let m = monitor.clone();
    cdp.on_event("Target.targetCreated", move |ev| m.target_created(ev));
    let m = monitor.clone();
    cdp.on_event("Network.webTransportCreated", move |ev| m.web_transport(ev));
    let m = monitor.clone();
    cdp.on_event("Runtime.bindingCalled", move |ev| m.binding(ev));
    // ADR 0011 section 5 item 6: the requests in flight, kept on this side (`crate::inflight`).
    let m = monitor.clone();
    cdp.on_event("Network.requestWillBeSent", move |ev| m.request_sent(ev));
    let m = monitor.clone();
    cdp.on_event("Network.loadingFinished", move |ev| m.request_ended(ev));
    let m = monitor.clone();
    cdp.on_event("Network.loadingFailed", move |ev| m.request_ended(ev));
    let m = monitor.clone();
    cdp.on_event("Page.frameNavigated", move |ev| m.navigated(ev));
    let m = monitor;
    cdp.on_event("Target.detachedFromTarget", move |ev| m.detached(ev));
    rx
}

/// `Emulation.setEmulatedMedia` with reduced motion only (ADR 0011 section 5 item 4 (a)); the colour scheme is
/// added with every `Session::set_view`, which sends both.
fn reduced_motion() -> Value {
    json!({ "media": "", "features": [{ "name": "prefers-reduced-motion", "value": "reduce" }] })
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

    /// The refusal of a target, once per target id.
    fn record_unexpected(&self, target_id: &str, kind: &str, url: &str) {
        let first = self
            .recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(target_id.to_owned());
        if first {
            self.layers.report().add(Violation::UnexpectedTarget {
                kind: peer_text(kind),
                url: peer_text(url),
            });
        }
    }

    /// `Target.targetCreated` (from `Target.setDiscoverTargets`): a target of a type the test may not have is
    /// recorded **even if no attach ever follows**, and **Chrome is killed at once**, after the violation is
    /// recorded: a worker that is announced and never attached is never paused or refused by the harness, and
    /// the page can navigate itself, which releases it (M40, round 6). Pages and iframes come with an attach (judged there), and the types the filter
    /// excludes are Chrome's own.
    fn target_created(&self, ev: &Event) {
        let target_id = text(&ev.params, &["targetInfo", "targetId"]);
        let kind = text(&ev.params, &["targetInfo", "type"]);
        let url = text(&ev.params, &["targetInfo", "url"]);
        if kind == "page" || kind == "iframe" || crate::targets::ATTACH_EXCLUDED.contains(&kind) {
            return;
        }
        if !target_allowed(kind, target_id, &self.adopted) {
            self.record_unexpected(target_id, kind, url);
            // The violation is in the report; now nothing may be left that a navigation of the page can
            // release. A **worker** that is announced and never attached is never paused or refused by the
            // harness, so Chrome is killed at once (M40, round 6). Other types (a `rel=prerender` target is
            // `other`) are attached and refused as before: killing for them would cut a test short (the
            // page's own reports of the same task are lost) for nothing a navigation can release.
            if kind.ends_with("worker") {
                self.layers
                    .note_uninert(&format!("{} target {target_id} announced", peer_text(kind)));
            }
        }
    }

    /// A target went away: its clock script is no longer followed.
    fn detached(&self, ev: &Event) {
        let session = text(&ev.params, &["sessionId"]);
        if !session.is_empty() {
            self.layers.page_clock().forget(session);
            self.layers.in_flight().forget_session(session);
        }
    }

    /// Whether `session` is a refused target's: what it requests is failed, so it never counts as in flight.
    fn is_refused(&self, session: &str) -> bool {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(session)
    }

    /// `Network.requestWillBeSent`: inserts the request id (a redirect repeats it with the same id).
    fn request_sent(&self, ev: &Event) {
        let Some(session) = ev.session_id.as_deref() else {
            return;
        };
        let id = text(&ev.params, &["requestId"]);
        if id.is_empty() || self.is_refused(session) {
            return;
        }
        self.layers.in_flight().will_be_sent(
            session,
            id,
            text(&ev.params, &["request", "url"]),
            text(&ev.params, &["type"]),
        );
        self.layers.in_flight().sent_by(
            session,
            id,
            text(&ev.params, &["frameId"]),
            text(&ev.params, &["loaderId"]),
        );
    }

    /// `Page.frameNavigated`: a new document is there, and the requests of the one before it never say that they ended.
    fn navigated(&self, ev: &Event) {
        let (Some(session), Some(frame)) = (ev.session_id.as_deref(), ev.params.get("frame"))
        else {
            return;
        };
        self.layers.in_flight().navigated(
            session,
            text(frame, &["id"]),
            text(frame, &["loaderId"]),
            frame.get("parentId").is_none(),
        );
    }

    /// `Network.loadingFinished` and `Network.loadingFailed`: the request is over.
    fn request_ended(&self, ev: &Event) {
        let Some(session) = ev.session_id.as_deref() else {
            return;
        };
        if self.is_refused(session) {
            return;
        }
        self.layers
            .in_flight()
            .ended(session, text(&ev.params, &["requestId"]));
    }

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
            self.record_unexpected(&target_id, &kind, url);
            self.refuse(target_id, kind, session.map(str::to_owned), waiting);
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
        let steps: [(&str, Value); 13] = [
            (
                "Fetch.enable",
                json!({ "patterns": [{ "urlPattern": "*" }] }),
            ),
            ("Network.enable", json!({})),
            ("Audits.enable", json!({})),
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
            // ADR 0011 section 5: the random source is seeded (a registration of its own, never removed).
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": random_source(RANDOM_SEED), "runImmediately": true }),
            ),
            // ADR 0011 section 4, "Time zone and locale": the environment already says `TZ=UTC` and no
            // `LANG`; the overrides make the page's `Intl` independent of it.
            (
                "Emulation.setTimezoneOverride",
                json!({ "timezoneId": "UTC" }),
            ),
            ("Emulation.setLocaleOverride", json!({ "locale": "en-US" })),
            // ADR 0011 section 5 item 4 (a): reduced motion is emulated from the first document on (the
            // colour scheme is added with every `Session::set_view`).
            ("Emulation.setEmulatedMedia", reduced_motion()),
            ("Page.enable", json!({})),
            ("Target.setAutoAttach", auto_attach_params()),
        ];
        for (method, params) in steps {
            if let Err(e) = self.cdp.send(Some(&session), method, params).await {
                self.setup_failed(&target_id, &kind, method.to_owned(), &e.to_string());
                return;
            }
        }
        // The clock script: a registration of its own (the only one that is ever replaced), at the instant
        // the page clock has now, running in the first document of a paused target at once.
        if let Err(e) = crate::clock::sync_target(&self.cdp, &self.layers, &session).await {
            // A target that detached meanwhile is gone, not broken: nothing to record or close.
            if self
                .layers
                .page_clock()
                .sessions()
                .iter()
                .all(|s| *s != session)
            {
                return;
            }
            self.setup_failed(
                &target_id,
                &kind,
                "Page.addScriptToEvaluateOnNewDocument (the clock)".to_owned(),
                &e.to_string(),
            );
            return;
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
            self.finish(Ok(Session::for_page(
                self.cdp.clone(),
                session,
                self.layers.clone(),
            )));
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

    /// **What cannot be held inert ends the browser.** A dedicated worker has no `Fetch`
    /// (`'Fetch.enable' wasn't found`) and cannot be closed (`Specified target doesn't support closing`):
    /// it stays paused, which is inert only until something releases it (a navigation of its page, a detach;
    /// measured, M40). Such a target is listed in `Layers::uninert`, **after** its violation is recorded, and
    /// listing it **kills Chrome at once**; the end-of-test check then returns the recorded violations. There
    /// is no navigation and no `Browser.close` anywhere at the end of a test. `Network` and `Runtime` are
    /// enabled first so that what such a target opens before the kill is at least logged.
    ///
    /// A refused target is **failed closed and resumed, and then left alone** (#469 asked for a close
    /// instead of a resume; both halves of that were measured not to work, M31):
    ///
    /// - Every request of its session is failed (`Fetch.enable`, and the session is in `refused`), so the
    ///   navigation of a popup to another loopback port reaches nobody: the request is held until the
    ///   target is resumed, and by then `Fetch` is on.
    /// - The binding, the reporter and the WebRTC wrapper run **in its first document at once**
    ///   (`runImmediately`): the opener can reach that document before anything else does
    ///   (`w.RTCPeerConnection`), and its script continues as soon as the popup is resumed (M32).
    /// - It is resumed, because a `window.open` inside a click handler is synchronous in the opener and
    ///   waits for the popup: a paused popup holds the opener's `Input.dispatchMouseEvent` open for as
    ///   long as it stays paused, even after `Target.closeTarget` answered `success`.
    /// - **If any of those steps fails the target is closed and not resumed**: resumed, it would run with
    ///   nothing failing its requests or no wrapper in its first document. The cost: a popup opened by a
    ///   click is then never resumed, so the opener's `Input.dispatchMouseEvent` does not return (the
    ///   opener waits for the popup). The `LayerSetup` entry names the failed step; a test helper that
    ///   times out on the click should print `Report::entries` (the planted tests' `click` does).
    /// - Otherwise it is **not closed**. Closing it right after the resume races with the request: a request that
    ///   `Fetch` has paused but the harness has not yet answered is *continued* by Chrome when the target
    ///   goes away, and `GET /popup` reached the other listener in about one run in four. The popup stays
    ///   open, with every request it makes failed, until the browser is torn down.
    ///
    /// All of it runs in a task, so the dispatcher is free to handle the events that this very sequence
    /// causes.
    fn refuse(
        self: &Arc<Self>,
        target_id: String,
        kind: String,
        session: Option<String>,
        waiting: bool,
    ) {
        let Some(session) = session else {
            // Nothing can be enabled without a session: closing it is all that is left.
            self.close_target(target_id);
            return;
        };
        self.layers.note_refused_session(&session);
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.clone());
        let me = self.clone();
        tokio::spawn(async move {
            let ports = me.layers.ice_ports().snapshot();
            // `Network` and `Runtime` first: a worker has no `Fetch`, and what it opens is then at least
            // logged (`webSocketCreated`, `webTransportCreated`) before the failing steps.
            let steps: [(&str, Value); 8] = [
                ("Network.enable", json!({})),
                ("Runtime.enable", json!({})),
                (
                    "Fetch.enable",
                    json!({ "patterns": [{ "urlPattern": "*" }] }),
                ),
                ("Audits.enable", json!({})),
                ("Runtime.addBinding", json!({ "name": BINDING })),
                (
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": reporter_source(), "runImmediately": true }),
                ),
                (
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": rtc_wrapper_source(&ports), "runImmediately": true }),
                ),
                // Its own children (a popup's iframes) and its WebSockets are logged and paused too.
                ("Target.setAutoAttach", auto_attach_params()),
            ];
            for (method, params) in steps {
                if let Err(e) = me.cdp.send(Some(&session), method, params).await {
                    // A layer that cannot be enabled (no `Fetch` in a worker, a closed target): the
                    // target must not run, so it is closed and **not resumed** (ADR 0011 3.7 (d)).
                    me.layers.report().add(Violation::LayerSetup {
                        kind: peer_text(&kind),
                        detail: format!("{method}: {}", peer_text(&e.to_string())),
                    });
                    if kind != "page" {
                        // A worker cannot be failed closed and cannot be closed: it is paused and must
                        // stay paused, so nothing may navigate the page or close the browser (M40).
                        me.layers
                            .note_uninert(&format!("{kind} target {target_id}: {method} failed"));
                    }
                    me.close_target(target_id);
                    return;
                }
            }
            if waiting {
                // A failed resume leaves the target paused, which is inert.
                let _resumed = me
                    .cdp
                    .send(Some(&session), "Runtime.runIfWaitingForDebugger", json!({}))
                    .await;
            }
        });
    }

    /// `Target.closeTarget` for a target that cannot be failed closed (it has no session, or a layer could
    /// not be enabled on it). A refusal (a worker cannot be closed) leaves the target paused at start, which
    /// is inert only until something releases it; the violation is already recorded.
    ///
    /// **A close that errors means the target cannot be held inert**: a dedicated worker answers "Specified
    /// target doesn't support closing" and stays paused (measured, M40). A `LayerSetup` entry of kind
    /// `target` is recorded, then the target is listed in `uninert`, which kills Chrome at once.
    fn close_target(&self, target_id: String) {
        let cdp = self.cdp.clone();
        let layers = self.layers.clone();
        tokio::spawn(async move {
            if let Err(e) = cdp
                .send(None, "Target.closeTarget", json!({ "targetId": target_id }))
                .await
            {
                let why = peer_text(&e.to_string());
                // The violation first, then the kill: the report is what the check returns.
                layers.report().add(Violation::LayerSetup {
                    kind: "target".to_owned(),
                    detail: format!("Target.closeTarget: {why}"),
                });
                layers.note_uninert(&format!("{target_id}: {why}"));
            }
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

    /// `Audits.issueAdded` with a `ContentSecurityPolicyIssue`: the browser's own report of a CSP violation,
    /// independent of any page script. Report-only policies are not violations of the test.
    fn issue(&self, ev: &Event) {
        let issue = ev.params.get("issue");
        if issue.map(|i| text(i, &["code"])) != Some("ContentSecurityPolicyIssue") {
            return;
        }
        let Some(details) = issue.and_then(|i| i.get("details")) else {
            return;
        };
        let d = details.get("contentSecurityPolicyIssueDetails");
        let get = |k: &str| d.map_or("", |d| text(d, &[k]));
        if d.and_then(|d| d.get("isReportOnly"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return;
        }
        self.layers.report().add(Violation::CspIssue {
            directive: peer_text(get("violatedDirective")),
            blocked: peer_text(get("blockedURL")),
        });
    }

    /// A dialog (`alert`, `beforeunload`, `confirm`) blocks the page's script and its navigations until it is
    /// answered: accept it on its own session so that a test's own navigation or script is not held by it.
    /// (There is no end-of-test navigation: the end of a test is the fence and a kill.)
    fn dialog(&self, ev: &Event) {
        let Some(session) = ev.session_id.clone() else {
            return;
        };
        let cdp = self.cdp.clone();
        tokio::spawn(async move {
            // The page may be gone already.
            let _answer = cdp
                .send(
                    Some(&session),
                    "Page.handleJavaScriptDialog",
                    json!({ "accept": true }),
                )
                .await;
        });
    }

    fn web_transport(&self, ev: &Event) {
        self.layers.report().add(Violation::WebTransport {
            url: peer_text(text(&ev.params, &["url"])),
        });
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
                    "link" => Violation::SpeculativeLink {
                        rel: peer_text(text(&v, &["r"])),
                        url: peer_text(text(&v, &["u"])),
                    },
                    "api" => Violation::ForbiddenApi {
                        name: peer_text(text(&v, &["m"])),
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
