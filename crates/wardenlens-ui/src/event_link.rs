//! The page's connection to the event socket (wasm only; tasks #325 and #326): opens `ops::EVENTS_WS`, hands every text frame to
//! `event_stream::Session` and what comes back to the page, and reopens the socket after a drop with a growing delay
//! (`event_stream::Backoff`, jittered, and reset only by a connection that stayed up `STABLE_MS` after its snapshot). The Recent
//! page and the Live grid each open one for as long as they are on screen; they are never on screen together, so the server sees
//! one socket per page session. Sharing one socket across browser tabs (ADR 0007 section 9, "UI guidance") is #626.
//!
//! What a close means is `event_stream::close_action` (a pure table of the close code): `4401` stops the link and tells the page
//! [`LinkState::SignedOut`], together with the session token the page had when that connection was opened
//! (`on_signed_out`); the page ends the session only if it is still that session (`end_session_from`,
//! `SessionState::after_unauthenticated_from`), and the route guard sends the user to the login page, which remembers where
//! they were. The token is read at every (re)connect, so a same-user CSRF refresh (a new token, the page survives) does not
//! make a later revoke look like one from an older sign-in, while a connection opened before a new sign-in cannot end it. Every other code reconnects; `1011` shows [`LinkState::Busy`] until the next
//! snapshot. A refused upgrade (`429`, `503`) reads as a close with 1006 whose status the browser hides: a connection that never
//! reached a snapshot, which waits at least the server's `Retry-After` (`Backoff::on_close`, `RETRY_AFTER_MS`).
//!
//! The link ends with [`EventLink::stop`]: callbacks and timers that outlive it end themselves.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::task::spawn_local;

use crate::api::urls::event_socket_url;
use crate::event_stream::{
    Backoff, CloseAction, LinkState, MAX_TEXT, Session, Step, close_action, state_after_close,
};
use crate::stream::plan::ws_url;
use crate::web::{EventSocket, now_ms, page_origin, sleep_ms};

/// The close code the browser reports when it saw no close frame, and the one used when it refused to open the socket at all.
const CLOSE_NO_FRAME: u16 = 1006;

/// A random number of thousandths, 0 to 999, for the reconnect jitter.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Math.random() is in [0, 1), so the product is in [0, 1000)"
)]
fn jitter_thousandths() -> u32 {
    (js_sys::Math::random() * 1000.0) as u32
}

/// What the page does on a revoke, given the token the revoked connection was opened under.
type SignedOutFn = dyn Fn(Option<&str>);

/// One page's event socket.
pub(crate) struct EventLink {
    /// Cleared by [`EventLink::stop`].
    alive: Cell<bool>,
    session: RefCell<Session>,
    socket: RefCell<Option<EventSocket>>,
    backoff: RefCell<Backoff>,
    /// What the page shows until the next snapshot: connecting, or busy after a `1011`.
    waiting: Cell<LinkState>,
    /// The session token as it is now (ADR 0007 W2b): read at each (re)connect.
    token_now: Box<dyn Fn() -> Option<String>>,
    /// The token the open (or last) connection was made under.
    opened_under: RefCell<Option<String>>,
    on_step: Box<dyn Fn(Step)>,
    on_state: Box<dyn Fn(LinkState)>,
    on_signed_out: Box<SignedOutFn>,
}

impl EventLink {
    /// A link that has not connected yet. `on_step` gets every step the session hands over except `Nothing`; `on_state` is told
    /// [`LinkState::Live`] when a snapshot has arrived, [`LinkState::Connecting`] when a connection is opened or lost,
    /// [`LinkState::Busy`] instead after a `1011` until the next snapshot, and [`LinkState::SignedOut`] (once, then never again) when the server closed with `4401`. `token_now` is the session's token
    /// at the moment it is called, read at every (re)connect; `on_signed_out` gets the token of the connection that was
    /// revoked (just before `on_state` is told `SignedOut`).
    pub(crate) fn new(
        token_now: impl Fn() -> Option<String> + 'static,
        on_step: impl Fn(Step) + 'static,
        on_state: impl Fn(LinkState) + 'static,
        on_signed_out: impl Fn(Option<&str>) + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            alive: Cell::new(true),
            session: RefCell::new(Session::new()),
            socket: RefCell::new(None),
            backoff: RefCell::new(Backoff::new()),
            waiting: Cell::new(LinkState::Connecting),
            token_now: Box::new(token_now),
            opened_under: RefCell::new(None),
            on_step: Box::new(on_step),
            on_state: Box::new(on_state),
            on_signed_out: Box::new(on_signed_out),
        })
    }

    /// Opens (or reopens) the socket. The previous socket, which has closed, is dropped here, outside its own callback.
    pub(crate) fn open(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        drop(self.socket.borrow_mut().take());
        *self.opened_under.borrow_mut() = (self.token_now)();
        self.session.borrow_mut().on_connect();
        self.backoff.borrow_mut().on_connect();
        (self.on_state)(self.waiting.get());
        let url = event_socket_url().ok().and_then(|path| {
            page_origin().and_then(|(protocol, host)| ws_url(&protocol, &host, &path))
        });
        let socket = url.and_then(|url| {
            let on_text = {
                let link = Rc::clone(self);
                move |text: String| link.on_frame(&text)
            };
            let on_close = {
                let link = Rc::clone(self);
                move |code| link.on_closed(code)
            };
            EventSocket::open(&url, MAX_TEXT, on_text, on_close)
        });
        let refused = socket.is_none();
        *self.socket.borrow_mut() = socket;
        if refused {
            // The browser refused the socket (no event ever fires): try again later, as for a drop.
            self.on_closed(CLOSE_NO_FRAME);
        }
    }

    /// Ends the link: the socket is closed and nothing is reopened.
    pub(crate) fn stop(&self) {
        self.alive.set(false);
        drop(self.socket.borrow_mut().take());
    }

    fn on_closed(self: &Rc<Self>, code: u16) {
        if !self.alive.get() {
            return;
        }
        let server_asked = match close_action(code) {
            CloseAction::SignedOut => {
                // Stop for good. The closed socket stays in its slot (it cannot be dropped inside its own callback) until
                // `stop` or the link itself goes.
                self.alive.set(false);
                let opened_under = self.opened_under.borrow().clone();
                (self.on_signed_out)(opened_under.as_deref());
                (self.on_state)(LinkState::SignedOut);
                return;
            }
            CloseAction::Retry { server_asked } => server_asked,
        };
        self.waiting.set(state_after_close(code));
        (self.on_state)(self.waiting.get());
        let jitter = jitter_thousandths();
        let delay = self
            .backoff
            .borrow_mut()
            .on_close(server_asked, now_ms(), jitter);
        let delay = i32::try_from(delay).unwrap_or(i32::MAX);
        let link = Rc::clone(self);
        spawn_local(async move {
            sleep_ms(delay).await;
            link.open();
        });
    }

    fn on_frame(&self, text: &str) {
        if !self.alive.get() {
            return;
        }
        let step = self.session.borrow_mut().on_text(text);
        match step {
            Step::Nothing => {}
            Step::Snapshot { .. } => {
                self.waiting.set(LinkState::Connecting);
                self.backoff.borrow_mut().on_snapshot(now_ms());
                (self.on_state)(LinkState::Live);
                (self.on_step)(step);
            }
            Step::Event(_) => (self.on_step)(step),
        }
    }
}
