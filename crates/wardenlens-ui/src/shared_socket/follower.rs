//! A tab that does not hold the group's lock (task #626): the join, the replay, the takeover and the silence check.

use std::rc::Rc;

use leptos::task::spawn_local;
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen_futures::JsFuture;

use super::Inner;
use super::js::{Channel, request_lock, set_option};
use crate::event_share::{
    Act, BEAT_INTERVAL_MS, Envelope, JOIN_TIMEOUT_MS, LEADER_GONE_GRACE_MS, Mode, Out,
    PING_DEADLINE_MS,
};
use crate::web::{monotonic_ms, sleep_ms};

impl Inner {
    pub(super) fn start_follower(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let channel = Channel::open(&self.group, move |raw| {
            if let Some(inner) = weak.upgrade() {
                inner.on_follower_channel(&raw);
            }
        });
        let Some(channel) = channel else {
            // The follower has no channel to join on: its own socket, as after a join that is never answered.
            self.election.borrow_mut().on_join_timeout();
            self.open_direct_later();
            return;
        };
        channel.post(
            &Envelope::Join {
                from: self.id.clone(),
            }
            .encode(&self.tag),
        );
        *self.channel.borrow_mut() = Some(channel);
        self.queue_for_takeover();
        self.watch_leader();
        let weak = Rc::downgrade(self);
        spawn_local(async move {
            sleep_ms(JOIN_TIMEOUT_MS).await;
            if let Some(inner) = weak.upgrade() {
                inner.on_join_timeout();
            }
        });
    }

    /// Queues a request for the lock; its grant means the leader's tab is gone (S8).
    fn queue_for_takeover(self: &Rc<Self>) {
        let controller = web_sys::AbortController::new().ok();
        let options = js_sys::Object::new();
        if let Some(controller) = &controller {
            set_option(&options, "signal", &controller.signal());
        }
        *self.abort.borrow_mut() = controller;
        let weak = Rc::downgrade(self);
        let callback = Closure::once_into_js(move |_lock: JsValue| -> JsValue {
            if let Some(inner) = weak.upgrade() {
                inner.on_queued_grant();
            }
            JsValue::UNDEFINED
        });
        if let Ok(promise) = request_lock(&self.group, &options, &callback) {
            // An aborted request rejects; that is how it ends and nothing to report.
            spawn_local(async move {
                let _ = JsFuture::from(promise).await;
            });
        }
    }

    /// The silence check (S13), every [`BEAT_INTERVAL_MS`], for as long as this tab follows: an acked follower that has heard
    /// nothing of its leader for `LEADER_SILENCE_MS` posts a `ping` and checks again after [`PING_DEADLINE_MS`] on its own
    /// clock; only a leader that has said nothing at all by then is taken for gone.
    fn watch_leader(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        spawn_local(async move {
            loop {
                let wait = match weak.upgrade() {
                    Some(inner) if inner.election.borrow().probing() => PING_DEADLINE_MS,
                    _ => BEAT_INTERVAL_MS,
                };
                sleep_ms(wait).await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if !inner.is_alive() || inner.election.borrow().mode() != Mode::Following {
                    return;
                }
                let act = inner.election.borrow_mut().on_tick(monotonic_ms());
                match act {
                    Act::Probe => {
                        let ping = Envelope::Ping {
                            from: inner.id.clone(),
                        }
                        .encode(&inner.tag);
                        if let Some(channel) = inner.channel.borrow().as_ref() {
                            channel.post(&ping);
                        }
                    }
                    Act::Silent => {
                        inner.end_follow();
                        let out = inner.gate.borrow_mut().on_silence();
                        if let Some(Out::Close(code)) = out {
                            inner.notify(code);
                        }
                        return;
                    }
                    _ => {}
                }
            }
        });
    }

    fn on_follower_channel(self: &Rc<Self>, raw: &str) {
        if !self.alive.get() || self.notified.get() {
            return;
        }
        let outs = self.gate.borrow_mut().on_message(raw);
        if self.gate.borrow().acked() {
            self.election.borrow_mut().on_ack();
        }
        if self.gate.borrow_mut().take_heard() {
            self.election.borrow_mut().on_heard(monotonic_ms());
        }
        for out in outs {
            // A page callback may drop this instance (or end the connection) while the outputs are handed over.
            if !self.alive.get() {
                return;
            }
            match out {
                Out::Text(text) => {
                    if !self.notified.get() {
                        (self.on_text)(text);
                    }
                }
                Out::Close(code) => {
                    // Whatever the election says (a close that follows the grant, S12), the channel goes.
                    self.election.borrow_mut().on_leader_close();
                    self.end_follow();
                    self.notify(code);
                }
            }
        }
    }

    /// The leader did not answer the join in time: this connection is the tab's own.
    pub(super) fn on_join_timeout(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        let act = self.election.borrow_mut().on_join_timeout();
        if act == Act::OpenDirect {
            self.end_follow();
            self.open_direct_later();
        }
    }

    /// The queued request was granted: release it (by returning) and give an explicit `close` a moment to arrive first.
    pub(super) fn on_queued_grant(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        let act = self.election.borrow_mut().on_queued_grant();
        if act != Act::LeaderGone {
            return;
        }
        let weak = Rc::downgrade(self);
        spawn_local(async move {
            sleep_ms(LEADER_GONE_GRACE_MS).await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            if !inner.is_alive() {
                return;
            }
            let act = inner.election.borrow_mut().on_grace_over();
            if act == Act::Abort {
                inner.end_follow();
                let out = inner.gate.borrow_mut().on_lock_released();
                if let Some(Out::Close(code)) = out {
                    inner.notify(code);
                }
            }
        });
    }
}
