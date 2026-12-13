//! The page's connection to the event socket (wasm only; tasks #325 and #326): opens `ops::EVENTS_WS`, hands every text frame
//! to `event_stream::Session` and what comes back to the page, and reopens the socket after a drop with a growing delay
//! (`event_stream::Backoff`, jittered, and reset only by a connection that stayed up `STABLE_MS` after its snapshot). The
//! Recent page and the Live grid each open one for as long as they are on screen; they are never on screen together, so the
//! server sees one socket per page session. The socket itself is a `shared_socket::SharedSocket` (#626, ADR 0007 section 9,
//! "One event socket for all tabs"): one tab of a session owns the real socket and the others listen on a `BroadcastChannel`,
//! and all of them see frames and closes exactly as from an own socket, so everything below applies to every tab unchanged
//! (a follower's close is the leader's, and its backoff, re-check and token rules stay its own).
//!
//! What a close means is `event_stream::close_action` (a pure table of the close code). `4401` is a revoke, and
//! `event_stream::Identity` decides what it ends. The token the page had at the (re)connect is kept
//! (`Identity::on_connect`). If it is still the page's token (or the page has none), the link stops, `on_signed_out` ends
//! that session (`SessionState::after_unauthenticated_from`) and the page is told [`LinkState::SignedOut`]; the route guard
//! sends the user to the login page. If the page's token moved on (a same-session CSRF refresh, or a newer sign-in of the
//! same user in another tab), the client cannot tell which session was revoked, so the link does not stop and does not end the
//! session: it re-checks the session through the hooked client (`recheck`). A `401` ends the session (the hook), a valid
//! session reconnects at once under the current token (a `4401` on that connection ends the session, so this cannot loop; this
//! is for a re-check that a `4401` started, not for one that refused upgrades started, below),
//! and a failed or timed-out (`RECHECK_TIMEOUT_MS`) re-check is run again after the backoff delay, without reopening the
//! socket (a revoked session's upgrade is refused with a `401` the browser reports as 1006). The page shows
//! [`LinkState::Connecting`] from the `4401` on. A `401` that arrives after the page's token moved again reconnects under
//! the newer token instead of stopping (`Identity::moved_since_recheck`). A revoke while the socket is down is refused at the
//! upgrade, which reads as close 1006 with no frame: after `REFUSED_RECHECK_AFTER` such closes in a row the link runs the same
//! re-check (`Identity::on_retry_close`; a `401` shows the login, an active session reconnects after the backoff and its
//! `Retry-After` floor, `Recovery::ReconnectAfterBackoff`, so the refusals are never retried sooner than for any other refused
//! upgrade). Every other close code reconnects; `1011` shows
//! [`LinkState::Busy`] until the next snapshot. A refused upgrade (`429`, `503`) reads as a close with 1006 whose status the
//! browser hides: a connection that never reached a snapshot, which waits at least the server's `Retry-After`
//! (`Backoff::on_close`, `RETRY_AFTER_MS`).
//!
//! The link ends with [`EventLink::stop`]: callbacks and timers that outlive it end themselves.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use leptos::task::spawn_local;

use crate::api::urls::event_socket_url;
use crate::event_stream::{
    Backoff, CLOSE_NO_FRAME, CloseAction, Identity, LinkState, MAX_TEXT, Recheck, Recovery, Revoke,
    Session, Step, close_action, state_after_close,
};
use crate::shared_socket::SharedSocket;
use crate::stream::plan::ws_url;
use crate::web::{now_ms, page_origin, sleep_ms};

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

/// How long the session re-check may take before it counts as failed.
pub(crate) const RECHECK_TIMEOUT_MS: i32 = 10_000;

/// What the page does on a revoke, given the token the revoked connection was opened under.
type SignedOutFn = dyn Fn(Option<&str>);

/// The session re-check after a stale `4401` (`session::recheck_session`).
type RecheckFn = dyn Fn() -> Pin<Box<dyn Future<Output = Recheck>>>;

/// One page's event socket.
pub(crate) struct EventLink {
    /// Cleared by [`EventLink::stop`].
    alive: Cell<bool>,
    session: RefCell<Session>,
    socket: RefCell<Option<SharedSocket>>,
    backoff: RefCell<Backoff>,
    /// What the page shows until the next snapshot: connecting, or busy after a `1011`.
    waiting: Cell<LinkState>,
    /// The session token as it is now (ADR 0007 W2b): read at each (re)connect.
    token_now: Box<dyn Fn() -> Option<String>>,
    /// Which token the open (or last) connection was made under, and whether a re-check runs.
    identity: RefCell<Identity>,
    on_step: Box<dyn Fn(Step)>,
    on_state: Box<dyn Fn(LinkState)>,
    on_signed_out: Box<SignedOutFn>,
    recheck: Box<RecheckFn>,
}

impl EventLink {
    /// A link that has not connected yet. `on_step` gets every step the session hands over except `Nothing`; `on_state` is told
    /// [`LinkState::Live`] when a snapshot has arrived, [`LinkState::Connecting`] when a connection is opened or lost,
    /// [`LinkState::Busy`] instead after a `1011` until the next snapshot, and [`LinkState::SignedOut`] (once, then never
    /// again) when the server closed with `4401` and the session ended. `token_now` is the session's token at the moment it is
    /// called, read at every (re)connect and at a revoke; `on_signed_out` gets the token of the connection that was revoked
    /// (just before `on_state` is told `SignedOut`); `recheck` fetches the session through the hooked client when a revoke
    /// cannot be attributed to the page's current session (see the module docs).
    pub(crate) fn new(
        token_now: impl Fn() -> Option<String> + 'static,
        on_step: impl Fn(Step) + 'static,
        on_state: impl Fn(LinkState) + 'static,
        on_signed_out: impl Fn(Option<&str>) + 'static,
        recheck: impl Fn() -> Pin<Box<dyn Future<Output = Recheck>>> + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            alive: Cell::new(true),
            session: RefCell::new(Session::new()),
            socket: RefCell::new(None),
            backoff: RefCell::new(Backoff::new()),
            waiting: Cell::new(LinkState::Connecting),
            token_now: Box::new(token_now),
            identity: RefCell::new(Identity::new()),
            on_step: Box::new(on_step),
            on_state: Box::new(on_state),
            on_signed_out: Box::new(on_signed_out),
            recheck: Box::new(recheck),
        })
    }

    /// Opens (or reopens) the socket. The previous socket, which has closed, is dropped here, outside its own callback.
    pub(crate) fn open(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        drop(self.socket.borrow_mut().take());
        let token = (self.token_now)();
        self.identity.borrow_mut().on_connect(token.as_deref());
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
            SharedSocket::open(token.as_deref(), &url, MAX_TEXT, on_text, on_close)
        });
        let refused = socket.is_none();
        *self.socket.borrow_mut() = socket;
        if refused {
            // The browser refused the socket (no event ever fires): try again later, as for a drop.
            self.on_closed(CLOSE_NO_FRAME);
        }
    }

    /// Whether [`EventLink::stop`] or a revoke has not ended the link yet.
    fn running(&self) -> bool {
        self.alive.get()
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
                self.on_revoked();
                return;
            }
            CloseAction::Retry { server_asked } => server_asked,
        };
        self.waiting.set(state_after_close(code));
        let now = (self.token_now)();
        if self
            .identity
            .borrow_mut()
            .on_retry_close(code, now.as_deref())
        {
            // Repeated refusals may be a revoke the closed socket never saw: check the session (`Identity::on_retry_close`).
            (self.on_state)(self.waiting.get());
            self.run_recheck();
            return;
        }
        self.reconnect_later(server_asked);
    }

    /// A `4401`: see the module docs. The closed socket stays in its slot (it cannot be dropped inside its own callback) until
    /// the next `open`, `stop` or the link itself goes.
    fn on_revoked(self: &Rc<Self>) {
        let now = (self.token_now)();
        let verdict = self.identity.borrow_mut().on_revoke(now.as_deref());
        match verdict {
            Revoke::EndSession => self.end(),
            Revoke::Wait => {}
            Revoke::Recheck => {
                // The socket is gone: say so, so the page does not keep showing `synced` over a closed connection.
                self.waiting.set(LinkState::Connecting);
                (self.on_state)(LinkState::Connecting);
                self.run_recheck();
            }
        }
    }

    /// Runs the session re-check, raced against [`RECHECK_TIMEOUT_MS`] (a timeout is a failed re-check). Whichever finishes
    /// first hands its answer to `on_rechecked`; the other finds it settled and does nothing.
    fn run_recheck(self: &Rc<Self>) {
        let settled = Rc::new(Cell::new(false));
        let answer = Rc::clone(self);
        let answered = Rc::clone(&settled);
        spawn_local(async move {
            let result = (answer.recheck)().await;
            if !answered.replace(true) {
                answer.on_rechecked(result);
            }
        });
        let link = Rc::clone(self);
        spawn_local(async move {
            sleep_ms(RECHECK_TIMEOUT_MS).await;
            if !settled.replace(true) {
                link.on_rechecked(Recheck::Failed);
            }
        });
    }

    /// Stops the link for good and tells the page it is signed out.
    fn end(&self) {
        self.alive.set(false);
        let opened_under = self.identity.borrow().opened_under().map(str::to_owned);
        (self.on_signed_out)(opened_under.as_deref());
        (self.on_state)(LinkState::SignedOut);
    }

    fn on_rechecked(self: &Rc<Self>, result: Recheck) {
        if !self.alive.get() {
            return;
        }
        let recovery = self.identity.borrow_mut().on_recheck(result);
        match recovery {
            Recovery::Reconnect => self.open(),
            // Refused upgrades, not a revoke: wait the backoff and the `Retry-After` floor, like any refused upgrade.
            Recovery::ReconnectAfterBackoff => self.reconnect_later(false),
            Recovery::Ended => {
                // The hooked client has already ended the session it was built under. A token that is newer than the one the
                // re-check started under belongs to a newer sign-in that `401` did not end: the new connection's own `4401`
                // decides.
                let now = (self.token_now)();
                if self.identity.borrow().moved_since_recheck(now.as_deref()) {
                    self.open();
                } else {
                    self.alive.set(false);
                    (self.on_state)(LinkState::SignedOut);
                }
            }
            Recovery::Backoff => {
                self.waiting.set(LinkState::Connecting);
                self.recheck_later();
            }
        }
    }

    /// Runs the re-check again after the backoff delay. The socket stays closed.
    fn recheck_later(self: &Rc<Self>) {
        (self.on_state)(self.waiting.get());
        let delay = self.next_delay(false);
        let link = Rc::clone(self);
        spawn_local(async move {
            sleep_ms(delay).await;
            if !link.running() {
                return;
            }
            let now = (link.token_now)();
            link.identity.borrow_mut().begin_recheck(now.as_deref());
            link.run_recheck();
        });
    }

    /// The next backoff delay, in milliseconds.
    fn next_delay(&self, server_asked: bool) -> i32 {
        let jitter = jitter_thousandths();
        let delay = self
            .backoff
            .borrow_mut()
            .on_close(server_asked, now_ms(), jitter);
        i32::try_from(delay).unwrap_or(i32::MAX)
    }

    /// Reopens the socket after the backoff.
    fn reconnect_later(self: &Rc<Self>, server_asked: bool) {
        (self.on_state)(self.waiting.get());
        let delay = self.next_delay(server_asked);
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
        self.identity.borrow_mut().on_frame();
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
