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
//!
//! The parts: `js` (the browser calls), `leader` (the lock holder: socket, relay, beat, step-down) and `follower` (the channel,
//! the join, the takeover, the silence check).

mod follower;
mod js;
mod leader;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::event_share::{
    Act, CLOSE_LEADER_GONE, Election, Gate, Parking, Relay, group_name, new_id, session_tag,
};
use crate::event_stream::CLOSE_NO_FRAME;
use crate::web::EventSocket;
use js::{Channel, Lifecycle, apis_available, page_visible, random_u32};

thread_local! {
    /// The locks dropped leaders of this tab keep for the next connection (S14): the tab has one wasm instance, so this is
    /// the tab's.
    static PARKED: RefCell<Parking<js_sys::Function>> = const { RefCell::new(Parking::new()) };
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
    /// The leader's listeners for the page's freeze and hide.
    lifecycle: RefCell<Option<Lifecycle>>,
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
            lifecycle: RefCell::new(None),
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
        if act == Act::ReleaseLock {
            // The page is leaving or reconnecting: the followers are told, and in a visible tab the lock is kept a moment for the
            // tab's next connection (S14). A hidden tab's timers run late, so it lets go at once.
            inner.hand_over_lock(CLOSE_LEADER_GONE, page_visible());
        }
        // Whatever the role was, nothing stays on the group: the request is aborted, the channel closed and its handler
        // removed (S12). Both are idempotent.
        inner.end_follow();
        drop(inner.lifecycle.borrow_mut().take());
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

    /// The tab's own socket after the election: a refusal is a close of the connection.
    fn open_direct_later(self: &Rc<Self>) {
        if !self.open_direct() {
            self.notify(CLOSE_NO_FRAME);
        }
    }

    /// Stops listening and waiting: the queued lock request is aborted and the channel is closed with its handler removed. Safe
    /// to call in any role and any number of times; the channel stays in its slot (a handler that is running is never freed
    /// from inside itself) and goes with the instance.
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
