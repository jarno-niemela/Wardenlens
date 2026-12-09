//! The page's connection to the event socket (wasm only; tasks #325 and #326): opens `ops::EVENTS_WS`, hands every text frame to
//! `event_stream::Session` and what comes back to the page, and reopens the socket after a drop with a growing delay
//! (`event_stream::reconnect_delay_ms`). The Recent page and the Live grid each open one for as long as they are on screen; they
//! are never on screen together, so the server sees one socket per page session.
//!
//! The link ends with [`EventLink::stop`]: callbacks and timers that outlive it end themselves.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::task::spawn_local;

use crate::api::client::build_url;
use crate::api::ops::EVENTS_WS;
use crate::event_stream::{MAX_TEXT, Session, Step, reconnect_delay_ms};
use crate::stream::plan::ws_url;
use crate::web::{EventSocket, page_origin, sleep_ms};

/// One page's event socket.
pub(crate) struct EventLink {
    /// Cleared by [`EventLink::stop`].
    alive: Cell<bool>,
    session: RefCell<Session>,
    socket: RefCell<Option<EventSocket>>,
    /// Failed connections since a snapshot last arrived.
    failures: Cell<u32>,
    on_step: Box<dyn Fn(Step)>,
    on_live: Box<dyn Fn(bool)>,
}

impl EventLink {
    /// A link that has not connected yet. `on_step` gets every step the session hands over except `Nothing`; `on_live` is told
    /// `true` when a snapshot has arrived and `false` when a connection is opened or lost.
    pub(crate) fn new(
        on_step: impl Fn(Step) + 'static,
        on_live: impl Fn(bool) + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            alive: Cell::new(true),
            session: RefCell::new(Session::new()),
            socket: RefCell::new(None),
            failures: Cell::new(0),
            on_step: Box::new(on_step),
            on_live: Box::new(on_live),
        })
    }

    /// Opens (or reopens) the socket. The previous socket, which has closed, is dropped here, outside its own callback.
    pub(crate) fn open(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        drop(self.socket.borrow_mut().take());
        self.session.borrow_mut().on_connect();
        (self.on_live)(false);
        let url = build_url(&EVENTS_WS, &[], &[]).ok().and_then(|path| {
            page_origin().and_then(|(protocol, host)| ws_url(&protocol, &host, &path))
        });
        let socket = url.and_then(|url| {
            let on_text = {
                let link = Rc::clone(self);
                move |text: String| link.on_frame(&text)
            };
            let on_close = {
                let link = Rc::clone(self);
                move || link.on_closed()
            };
            EventSocket::open(&url, MAX_TEXT, on_text, on_close)
        });
        let refused = socket.is_none();
        *self.socket.borrow_mut() = socket;
        if refused {
            // The browser refused the socket (no event ever fires): try again later, as for a drop.
            self.on_closed();
        }
    }

    /// Ends the link: the socket is closed and nothing is reopened.
    pub(crate) fn stop(&self) {
        self.alive.set(false);
        drop(self.socket.borrow_mut().take());
    }

    fn on_closed(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        (self.on_live)(false);
        let failures = self.failures.get();
        self.failures.set(failures.saturating_add(1));
        let delay = i32::try_from(reconnect_delay_ms(failures)).unwrap_or(i32::MAX);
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
                self.failures.set(0);
                (self.on_live)(true);
                (self.on_step)(step);
            }
            Step::Event(_) => (self.on_step)(step),
        }
    }
}
