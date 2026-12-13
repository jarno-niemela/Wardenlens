//! The tab that holds the group's lock (task #626): the election, the real socket, the relay to the channel, the beat, and the
//! hand-over of the lock.

use std::rc::Rc;

use leptos::task::spawn_local;
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen_futures::JsFuture;

use super::js::{Channel, Lifecycle, request_lock, set_option};
use super::{Inner, PARKED};
use crate::event_share::{Act, BEAT_INTERVAL_MS, CLOSE_LEADER_GONE, Mode, PARK_MS};
use crate::event_stream::CLOSE_NO_FRAME;
use crate::web::{EventSocket, sleep_ms};

/// Calls a lock's resolver (a promise resolver does not throw).
fn let_go(release: &js_sys::Function) {
    let _ = release.call0(&JsValue::UNDEFINED);
}

/// The parking `id` ran out: lets go of its hold if nobody took it over.
fn let_go_parked(id: u64) {
    let release = PARKED.with(|p| p.borrow_mut().expire(id));
    if let Some(release) = release {
        let_go(&release);
    }
}

impl Inner {
    /// Asks for the group's lock, `ifAvailable`: granted is the leader, refused a follower, a rejection the tab's own socket.
    /// A lock that a leader of this tab dropped a moment ago (S14) is taken over instead, without asking.
    pub(super) fn request_leadership(self: &Rc<Self>) {
        let parked = PARKED.with(|p| p.borrow_mut().adopt(&self.group));
        if let Some(release) = parked {
            // As asynchronous as the lock's own answer: the page's close callback never runs inside the call that creates the
            // instance.
            let weak = Rc::downgrade(self);
            spawn_local(async move {
                match weak.upgrade() {
                    Some(inner) => inner.adopt_lock(release),
                    None => let_go(&release),
                }
            });
            return;
        }
        let weak = Rc::downgrade(self);
        let callback = Closure::once_into_js(move |lock: JsValue| -> JsValue {
            weak.upgrade()
                .map_or(JsValue::UNDEFINED, |inner| inner.on_lock_answer(&lock))
        });
        let options = js_sys::Object::new();
        set_option(&options, "ifAvailable", &JsValue::TRUE);
        let promise = request_lock(&self.group, &options, &callback);
        let weak = Rc::downgrade(self);
        spawn_local(async move {
            let failed = match promise {
                Ok(promise) => JsFuture::from(promise).await.is_err(),
                Err(_) => true,
            };
            if failed && let Some(inner) = weak.upgrade() {
                inner.on_lock_failed();
            }
        });
    }

    /// The tab's previous leader left its lock parked: this connection leads on it.
    fn adopt_lock(self: &Rc<Self>, release: js_sys::Function) {
        let act = if self.alive.get() {
            self.election.borrow_mut().on_lock_answer(true)
        } else {
            Act::None
        };
        if act == Act::StartSocket {
            *self.release.borrow_mut() = Some(release);
            self.start_leader();
        } else {
            let_go(&release);
        }
    }

    /// The lock request answered. What it returns holds the lock for a leader (a promise) and releases it for anybody else.
    fn on_lock_answer(self: &Rc<Self>, lock: &JsValue) -> JsValue {
        if !self.alive.get() {
            return JsValue::UNDEFINED;
        }
        let granted = !lock.is_null() && !lock.is_undefined();
        let act = self.election.borrow_mut().on_lock_answer(granted);
        match act {
            Act::StartSocket => {
                let held = js_sys::Promise::new(&mut |resolve, _reject| {
                    *self.release.borrow_mut() = Some(resolve);
                });
                self.start_leader();
                held.into()
            }
            Act::Join => {
                self.start_follower();
                JsValue::UNDEFINED
            }
            _ => JsValue::UNDEFINED,
        }
    }

    /// The lock request was rejected (or the call threw): only a tab still electing falls back.
    fn on_lock_failed(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        let act = self.election.borrow_mut().on_lock_failed();
        if act == Act::OpenDirect {
            self.open_direct_later();
        }
    }

    fn start_leader(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let channel = Channel::open(&self.group, move |raw| {
            if let Some(inner) = weak.upgrade() {
                inner.on_leader_channel(&raw);
            }
        });
        *self.channel.borrow_mut() = channel;
        let weak = Rc::downgrade(self);
        *self.lifecycle.borrow_mut() = Lifecycle::new(move || {
            if let Some(inner) = weak.upgrade() {
                inner.on_freeze();
            }
        });
        self.beat_loop();
        let socket = EventSocket::open(
            &self.url,
            self.max_text,
            self.text_handler(),
            self.close_handler(),
        );
        let refused = socket.is_none();
        *self.socket.borrow_mut() = socket;
        if refused {
            // The browser refused the socket (no event ever fires): a close, as on an unshared page.
            self.on_socket_closed(CLOSE_NO_FRAME);
        }
    }

    /// The leader's sign of life, every [`BEAT_INTERVAL_MS`], for as long as it leads (S13).
    fn beat_loop(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        spawn_local(async move {
            loop {
                sleep_ms(BEAT_INTERVAL_MS).await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if !inner.is_alive() || inner.election.borrow().mode() != Mode::Leader {
                    return;
                }
                let beat = inner.relay.borrow().on_beat();
                inner.post_all(&[beat]);
            }
        });
    }

    pub(super) fn on_leader_channel(&self, raw: &str) {
        if !self.alive.get() || self.election.borrow().mode() != Mode::Leader {
            return;
        }
        // A `join` gets its replay and a `ping` a `beat`, both here in the handler (a hidden tab's timers run late, its handlers
        // do not, S13).
        let replies = self.relay.borrow().on_channel_message(raw);
        self.post_all(&replies);
    }

    pub(super) fn post_all(&self, messages: &[String]) {
        if let Some(channel) = self.channel.borrow().as_ref() {
            for message in messages {
                channel.post(message);
            }
        }
    }

    /// The leader's socket (or the tab's own) delivered a frame.
    pub(super) fn on_socket_text(&self, text: &str) {
        if !self.alive.get() || self.notified.get() {
            return;
        }
        if self.election.borrow().mode() == Mode::Leader {
            let relayed = self.relay.borrow_mut().on_frame(text);
            if let Some(message) = relayed {
                self.post_all(&[message]);
            }
        }
        (self.on_text)(text.to_owned());
    }

    /// The leader's socket (or the tab's own) closed: the followers hear it, the lock goes, then the page.
    pub(super) fn on_socket_closed(&self, code: u16) {
        if !self.alive.get() {
            return;
        }
        let act = self.election.borrow_mut().on_socket_closed();
        if act == Act::ReleaseLock {
            self.hand_over_lock(code, false);
        }
        self.notify(code);
    }

    /// The leader's page freezes or is hidden for good (S13): the followers hear a close 1001, the lock goes, the real socket
    /// closes and the page reconnects when it runs again, as after any close.
    fn on_freeze(&self) {
        if !self.alive.get() {
            return;
        }
        let act = self.election.borrow_mut().on_freeze();
        if act == Act::ReleaseLock {
            self.hand_over_lock(CLOSE_LEADER_GONE, false);
            drop(self.socket.borrow_mut().take());
            self.notify(CLOSE_LEADER_GONE);
        }
    }

    /// Tells the followers the connection ended with `code`, closes the channel and releases the lock. With `park` the lock is
    /// kept for [`PARK_MS`] for the next connection of this tab (S14) and let go then if nobody takes it.
    pub(super) fn hand_over_lock(&self, code: u16, park: bool) {
        let message = self.relay.borrow().on_close(code);
        self.post_all(&[message]);
        self.end_follow();
        let Some(release) = self.release.borrow_mut().take() else {
            return;
        };
        if !park {
            let_go(&release);
            return;
        }
        let (id, older) = PARKED.with(|p| p.borrow_mut().park(&self.group, release));
        if let Some(older) = older {
            let_go(&older);
        }
        spawn_local(async move {
            sleep_ms(PARK_MS).await;
            let_go_parked(id);
        });
    }
}
