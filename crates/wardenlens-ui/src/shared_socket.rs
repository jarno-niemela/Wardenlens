//! One event socket for all tabs (wasm only; task #626, ADR 0007 section 9, "One event socket for all tabs"). A
//! [`SharedSocket`] is what `EventLink` holds instead of a bare `EventSocket`: it has the same two callbacks (a text frame, a close
//! code) and the same rule (dropping it ends it), but it first asks the browser which tab owns the socket of the page's session.
//!
//! * The tab that is granted the Web Lock `wardenlens.events.<tag>` is the leader. It opens the real socket, hands every frame
//!   to its own page and to the group's `BroadcastChannel`, and answers a `join` with a replay (`event_share::Relay`).
//! * Any other tab is a follower. It joins, hands its page what `event_share::Gate` lets through, and queues a request for the
//!   same lock: when the leader's tab goes, the grant is the signal, and the page sees a close and reconnects as after any close.
//! * A tab with no token, without Web Locks or `BroadcastChannel`, or whose join is not answered, opens its own socket.
//!
//! The roles and every rule are in `event_share` (pure, tested natively); this file only moves strings. Its discipline is
//! `EventLink`'s: one instance per connection, every callback checks that the instance is alive (a callback holds a `Weak`, so a
//! dropped instance is never kept alive by the browser), the page's close callback runs at most once and never inside the call
//! that creates the instance, and no `RefCell` borrow is held while a page callback runs. JS handlers that can be running are
//! never freed from inside themselves: a finished role closes its channel and aborts its request, and the closures go with
//! the instance.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use leptos::task::spawn_local;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use crate::event_share::{
    Act, CLOSE_LEADER_GONE, Election, Envelope, Gate, JOIN_TIMEOUT_MS, LEADER_GONE_GRACE_MS,
    MAX_ENVELOPE, Mode, Out, Relay, group_name, new_id, session_tag,
};
use crate::event_stream::CLOSE_NO_FRAME;
use crate::web::{EventSocket, sleep_ms};

/// A random 32-bit number (instance ids only; nothing depends on their secrecy).
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Math.random() is in [0, 1), so the product is in [0, 2^32)"
)]
fn random_u32() -> u32 {
    (js_sys::Math::random() * 4_294_967_296.0) as u32
}

fn key(name: &str) -> JsValue {
    JsValue::from_str(name)
}

/// `navigator.locks`, when the browser has Web Locks.
fn locks() -> Option<JsValue> {
    let navigator = js_sys::Reflect::get(&js_sys::global(), &key("navigator")).ok()?;
    let locks = js_sys::Reflect::get(&navigator, &key("locks")).ok()?;
    (!locks.is_undefined() && !locks.is_null()).then_some(locks)
}

/// Whether the global scope has a property `name`.
fn has_global(name: &str) -> bool {
    js_sys::Reflect::has(&js_sys::global(), &key(name)).unwrap_or(false)
}

/// Whether the browser has both Web Locks and `BroadcastChannel`.
fn apis_available() -> bool {
    locks().is_some() && has_global("BroadcastChannel")
}

/// Sets the property `name` of an options object.
fn set_option(options: &js_sys::Object, name: &str, value: &JsValue) {
    // A plain object accepts every property.
    let _ = js_sys::Reflect::set(options, &key(name), value);
}

/// `navigator.locks.request(name, options, callback)`; an error when the call itself throws.
fn request_lock(
    name: &str,
    options: &JsValue,
    callback: &JsValue,
) -> Result<js_sys::Promise, JsValue> {
    let locks = locks().ok_or(JsValue::UNDEFINED)?;
    let request: js_sys::Function = js_sys::Reflect::get(&locks, &key("request"))?.dyn_into()?;
    request
        .call3(&locks, &key(name), options, callback)?
        .dyn_into::<js_sys::Promise>()
}

/// A group's `BroadcastChannel` with its message handler.
struct Channel {
    channel: web_sys::BroadcastChannel,
    _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
}

impl Channel {
    fn open(group: &str, on_text: impl Fn(String) + 'static) -> Option<Self> {
        let channel = web_sys::BroadcastChannel::new(group).ok()?;
        let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
            move |event: web_sys::MessageEvent| {
                let data = event.data();
                let Some(text) = data.dyn_ref::<js_sys::JsString>() else {
                    return;
                };
                if usize::try_from(text.length()).map_or(true, |n| n > MAX_ENVELOPE) {
                    return;
                }
                on_text(String::from(text.clone()));
            },
        );
        channel.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        Some(Self {
            channel,
            _on_message: on_message,
        })
    }

    fn post(&self, text: &str) {
        // A closed channel throws; there is nobody left to tell.
        let _ = self.channel.post_message(&JsValue::from_str(text));
    }

    /// Stops listening and closes the channel; the handler's closure is kept until the instance goes.
    fn close(&self) {
        self.channel.set_onmessage(None);
        self.channel.close();
    }
}

struct Inner {
    alive: Cell<bool>,
    /// Whether the page has been told the connection ended.
    notified: Cell<bool>,
    election: RefCell<Election>,
    gate: RefCell<Gate>,
    relay: RefCell<Relay>,
    tag: String,
    group: String,
    id: String,
    url: String,
    max_text: usize,
    on_text: Rc<dyn Fn(String)>,
    on_close: Rc<dyn Fn(u16)>,
    /// The leader's real socket, or the tab's own.
    socket: RefCell<Option<EventSocket>>,
    channel: RefCell<Option<Channel>>,
    /// Resolves the promise that holds the lock (leader).
    release: RefCell<Option<js_sys::Function>>,
    /// Aborts the queued lock request (follower).
    abort: RefCell<Option<web_sys::AbortController>>,
}

/// The page's connection to the event socket: shared with the other tabs of the session when it can be, or its own.
pub(crate) struct SharedSocket {
    inner: Rc<Inner>,
}

impl SharedSocket {
    /// Starts a connection for the page whose session token is `token`. Calls `on_text` with every text frame and `on_close` with
    /// the close code, once, like `EventSocket::open`; `None` only when the tab's own socket is refused at once.
    pub(crate) fn open(
        token: Option<&str>,
        url: &str,
        max_text: usize,
        on_text: impl Fn(String) + 'static,
        on_close: impl Fn(u16) + 'static,
    ) -> Option<Self> {
        let tag = session_tag(token.unwrap_or_default());
        let id = new_id(random_u32(), random_u32());
        let (election, act) = Election::start(apis_available(), token.is_some());
        let inner = Rc::new(Inner {
            alive: Cell::new(true),
            notified: Cell::new(false),
            election: RefCell::new(election),
            gate: RefCell::new(Gate::new(&tag, &id)),
            relay: RefCell::new(Relay::new(&id, &tag)),
            group: group_name(&tag),
            tag,
            id,
            url: url.to_owned(),
            max_text,
            on_text: Rc::new(on_text),
            on_close: Rc::new(on_close),
            socket: RefCell::new(None),
            channel: RefCell::new(None),
            release: RefCell::new(None),
            abort: RefCell::new(None),
        });
        if act == Act::OpenDirect {
            if !inner.open_direct() {
                return None;
            }
        } else {
            inner.request_leadership();
        }
        Some(Self { inner })
    }
}

impl Drop for SharedSocket {
    fn drop(&mut self) {
        let inner = &self.inner;
        inner.alive.set(false);
        let act = inner.election.borrow_mut().on_drop();
        match act {
            Act::ReleaseLock => inner.hand_over_lock(CLOSE_LEADER_GONE),
            Act::Abort => inner.end_follow(),
            _ => {}
        }
        // The real socket (the leader's or the tab's own) closes with its handlers removed.
        drop(inner.socket.borrow_mut().take());
    }
}

impl Inner {
    fn is_alive(&self) -> bool {
        self.alive.get()
    }

    /// The tab's own socket, as before the amendment. `false` when the browser refuses it at once.
    fn open_direct(self: &Rc<Self>) -> bool {
        let socket = EventSocket::open(
            &self.url,
            self.max_text,
            self.text_handler(),
            self.close_handler(),
        );
        let opened = socket.is_some();
        *self.socket.borrow_mut() = socket;
        opened
    }

    fn text_handler(self: &Rc<Self>) -> impl Fn(String) + 'static {
        let weak: Weak<Self> = Rc::downgrade(self);
        move |text| {
            if let Some(inner) = weak.upgrade() {
                inner.on_socket_text(&text);
            }
        }
    }

    fn close_handler(self: &Rc<Self>) -> impl Fn(u16) + 'static {
        let weak: Weak<Self> = Rc::downgrade(self);
        move |code| {
            if let Some(inner) = weak.upgrade() {
                inner.on_socket_closed(code);
            }
        }
    }

    /// Asks for the group's lock, `ifAvailable`: granted is the leader, refused a follower, a rejection the tab's own socket.
    fn request_leadership(self: &Rc<Self>) {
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

    /// The tab's own socket after the election: a refusal is a close of the connection.
    fn open_direct_later(self: &Rc<Self>) {
        if !self.open_direct() {
            self.notify(CLOSE_NO_FRAME);
        }
    }

    // ---- leader ----

    fn start_leader(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let channel = Channel::open(&self.group, move |raw| {
            if let Some(inner) = weak.upgrade() {
                inner.on_leader_channel(&raw);
            }
        });
        *self.channel.borrow_mut() = channel;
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

    fn on_leader_channel(&self, raw: &str) {
        if !self.alive.get() || self.election.borrow().mode() != Mode::Leader {
            return;
        }
        let Some(Envelope::Join { from }) = Envelope::decode(raw, &self.tag) else {
            return;
        };
        let replies = self.relay.borrow().on_join(&from);
        self.post_all(&replies);
    }

    fn post_all(&self, messages: &[String]) {
        if let Some(channel) = self.channel.borrow().as_ref() {
            for message in messages {
                channel.post(message);
            }
        }
    }

    /// The leader's socket (or the tab's own) delivered a frame.
    fn on_socket_text(&self, text: &str) {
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
    fn on_socket_closed(&self, code: u16) {
        if !self.alive.get() {
            return;
        }
        let act = self.election.borrow_mut().on_socket_closed();
        if act == Act::ReleaseLock {
            self.hand_over_lock(code);
        }
        self.notify(code);
    }

    /// Tells the followers the connection ended with `code`, closes the channel and releases the lock.
    fn hand_over_lock(&self, code: u16) {
        let message = self.relay.borrow().on_close(code);
        self.post_all(&[message]);
        if let Some(channel) = self.channel.borrow().as_ref() {
            channel.close();
        }
        if let Some(release) = self.release.borrow_mut().take() {
            // A promise resolver does not throw.
            let _ = release.call0(&JsValue::UNDEFINED);
        }
    }

    // ---- follower ----

    fn start_follower(self: &Rc<Self>) {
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

    fn on_follower_channel(self: &Rc<Self>, raw: &str) {
        if !self.alive.get() || self.notified.get() {
            return;
        }
        let outs = self.gate.borrow_mut().on_message(raw);
        if self.gate.borrow().acked() {
            self.election.borrow_mut().on_ack();
        }
        for out in outs {
            match out {
                Out::Text(text) => {
                    if !self.notified.get() {
                        (self.on_text)(text);
                    }
                }
                Out::Close(code) => {
                    let act = self.election.borrow_mut().on_leader_close();
                    if act == Act::Abort {
                        self.end_follow();
                    }
                    self.notify(code);
                }
            }
        }
    }

    /// The leader did not answer the join in time: this connection is the tab's own.
    fn on_join_timeout(self: &Rc<Self>) {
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
    fn on_queued_grant(self: &Rc<Self>) {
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
            let out = inner.gate.borrow_mut().on_lock_released();
            if let Some(Out::Close(code)) = out {
                inner.end_follow();
                inner.notify(code);
            }
        });
    }

    /// A follower stops listening and waiting.
    fn end_follow(&self) {
        if let Some(controller) = self.abort.borrow_mut().take() {
            controller.abort();
        }
        if let Some(channel) = self.channel.borrow().as_ref() {
            channel.close();
        }
    }

    /// Tells the page the connection ended with `code`, once.
    fn notify(&self, code: u16) {
        if !self.alive.get() || self.notified.replace(true) {
            return;
        }
        (self.on_close)(code);
    }
}
