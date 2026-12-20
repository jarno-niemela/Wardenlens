//! The live video player of a tile and of the full-screen view (wasm only, task #305; ADR 0008 sections 4, 5 and 8).
//!
//! Everything that is a decision lives in the pure [`crate::stream`] modules and is tested natively; this file moves
//! bytes: a long-lived `fetch` (a client classed `local`) or a WebSocket (`remote`, or when HTTP says `use_ws`) into the
//! box reader or the message state machine, those into the bounded append queue, and the queue into a `SourceBuffer`
//! behind a `<video>`. Which transport a tile uses is decided by `stream::plan::pick_transport_with` (ADR 0008 section 8): `ws`
//! advice always wins; `http` advice opens HTTP unless the page positively read HTTP/1.x (an Unknown page told `http` opens
//! HTTP); with no advice only a multiplexed (h2 or h3) page does. HTTP also needs a local client and room in the
//! connection's budget; a WebSocket otherwise. It stops a stream by aborting its `fetch` (never by pausing the reader) or closing its socket.
//!
//! No JavaScript is written: only `web-sys` (ADR 0010 section 3). The video comes from the page's own origin
//! only (`mode: "same-origin"`, a same-origin WebSocket URL, CSP `connect-src 'self'` and `media-src blob:`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AbortController, BinaryType, CloseEvent, HtmlVideoElement, MediaSource, MediaSourceReadyState,
    MessageEvent, ReadableStreamDefaultReader, RequestCredentials, RequestInit, RequestMode,
    RequestRedirect, SourceBuffer, SourceBufferAppendMode, WebSocket,
};

use crate::api::client::{CSRF_HEADER, MAX_BODY, parse_error_code, parse_retry_after};
use crate::api::ops::GET_LIVE_CAPABILITIES;
use crate::api::resilience::{Recovery, media_csrf_stale};
use crate::api::urls::{LiveStream, live_stream_url};
use crate::event_link::RECHECK_TIMEOUT_MS;
use crate::event_stream::{Recheck, TileAuth, TileAuthEnd, TileNext};
use crate::session::{
    SessionState, authed_client, authed_client_abortable, end_session_from, recheck_session,
    session_token,
};
use crate::stream::boxes::BoxReader;
use crate::stream::capabilities::Capabilities;
use crate::stream::capabilities_cache::{Cache as CapabilitiesCache, Failure, Step, push_bounded};
use crate::stream::edge::{EdgeMemory, POLL_MS, TRIM_EVERY_MS, decide_remembering, trim_before};
use crate::stream::plan::{
    Answer, Backoff, Class, Escalation, Profile, Protocol, Transport, answer, ends_session,
    pick_transport_with, retry_wait_ms, ws_url,
};
use crate::stream::queue::AppendQueue;
use crate::stream::socket::{Event, MAX_TEXT, Session};
use crate::stream::{EndReason, Latch, MAX_BOX, MediaClock, Unit};
use crate::web::{monotonic_ms, page_origin, sleep_ms};

/// The subprotocol of the live video socket (ADR 0008 section 5).
const SUBPROTOCOL: &str = "wardenlens.v1";

/// Where a stream is, for the page and for the browser tests (`data-stream-state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    /// Not streaming: the tile is out of view, covered, offline, or the page is hidden.
    Stopped,
    /// A request or a socket is open and no media has arrived yet.
    Connecting,
    /// Media is arriving.
    Playing,
    /// The stream ended; the next attempt waits out its backoff.
    Retrying,
    /// The stream cannot work and is not retried: refused by the server, no MSE, an unplayable codec.
    Failed,
}

impl Status {
    /// The `data-stream-state` value.
    pub(crate) const fn attribute(self) -> &'static str {
        match self {
            Status::Stopped => "stopped",
            Status::Connecting => "connecting",
            Status::Playing => "playing",
            Status::Retrying => "retrying",
            Status::Failed => "failed",
        }
    }
}

/// A one-shot call for the capabilities document (`when_capabilities_known`).
type Watcher = Box<dyn FnOnce(Capabilities)>;

thread_local! {
    /// The page's protocol, read once (`None` until first asked).
    static PROTOCOL: Cell<Option<Protocol>> = const { Cell::new(None) };
    /// What the server said about the page's connection (the live capabilities document, #570, #717): the document for the
    /// life of the page, a failure for its session only (`CapabilitiesCache`).
    static CAPABILITIES: RefCell<CapabilitiesCache> = const { RefCell::new(CapabilitiesCache::new()) };
    /// The capabilities fetch in flight: every tile that asks while it runs waits on this promise.
    static CAPABILITIES_WAIT: RefCell<Option<js_sys::Promise>> = const { RefCell::new(None) };
    /// Who wants the document when it becomes known, later than they asked (the live grid's recap window, #618): each runs
    /// once, with the document, and is dropped.
    static CAPABILITIES_WATCHERS: RefCell<Vec<Watcher>> = const { RefCell::new(Vec::new()) };
    /// Tiles that hold an HTTP live stream now.
    static HTTP_OPEN: Cell<usize> = const { Cell::new(0) };
    /// `run_ws` calls that have not returned: a stopped stream whose session task never ends shows here.
    static WS_SESSIONS: Cell<usize> = const { Cell::new(0) };
}

/// The negotiated protocol of the page, `performance.getEntriesByType('navigation')[0].nextHopProtocol`, read once.
/// Anything unreadable is [`Protocol::Unknown`]: not multiplexed (every tile uses a WebSocket) unless the server advises `http`.
fn page_protocol() -> Protocol {
    if let Some(known) = PROTOCOL.with(Cell::get) {
        return known;
    }
    let next_hop = web_sys::window()
        .and_then(|w| w.performance())
        .and_then(|p| {
            let entries = p.get_entries_by_type("navigation");
            js_sys::Reflect::get(&entries.get(0), &"nextHopProtocol".into()).ok()
        })
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let protocol = Protocol::from_next_hop(&next_hop);
    PROTOCOL.with(|p| p.set(Some(protocol)));
    protocol
}

/// How long a tile waits for the capabilities before it detects instead, milliseconds. A server that does not answer
/// must not hold every tile back; the fetch is aborted then (its connection is released), and the timeout is a transient
/// failure: the page detects, and asks again after the backoff of `CapabilitiesCache`.
const CAPABILITIES_TIMEOUT_MS: i32 = 5_000;

/// How many watchers of the document are kept at once; the oldest is dropped (a page that is mounted again and again while
/// the server stays down must not grow them without end).
const CAPABILITIES_WATCHERS_MAX: usize = 8;

/// Calls `on_known` once with the capabilities document, now if the page has it, else when a fetch (the first, or a retry
/// after a transient failure) delivers it. It never runs for a failure: whoever asks keeps its own fallback until then.
pub(crate) fn when_capabilities_known(on_known: impl FnOnce(Capabilities) + 'static) {
    if let Some(known) = CAPABILITIES.with(|c| c.borrow().document()) {
        on_known(known);
        return;
    }
    CAPABILITIES_WATCHERS.with(|w| {
        push_bounded(
            &mut w.borrow_mut(),
            Box::new(on_known),
            CAPABILITIES_WATCHERS_MAX,
        );
    });
}

/// Hands the document to every watcher, once it is known.
fn tell_capabilities_watchers() {
    let Some(known) = CAPABILITIES.with(|c| c.borrow().document()) else {
        return;
    };
    // Taken out first: a watcher may register another, and none may run while the list is borrowed.
    let watchers = CAPABILITIES_WATCHERS.with(|w| std::mem::take(&mut *w.borrow_mut()));
    for watcher in watchers {
        watcher(known);
    }
}

/// What the server says about the page's connection (ADR 0008 section 8, #570, #717), shared by every tile: the first
/// caller starts the fetch, the others wait for it. The document is kept for the life of the page. A fetch that fails, times
/// out or answers something that is not the document knows nothing ([`Capabilities::NONE`]), so the tile detects as it did
/// before; that failure is kept for the session it happened under, and a new session (another CSRF token: a sign-in after a
/// `401`) or, for a transient failure, the backoff of `CapabilitiesCache` asks again, at most twice per session.
pub(crate) async fn page_capabilities(session: RwSignal<SessionState>) -> Capabilities {
    let token = session_token(session);
    let step = CAPABILITIES.with(|c| c.borrow_mut().ask(token.as_deref(), monotonic_ms()));
    let waiting = match step {
        Step::Use(known) => return known,
        Step::Wait => CAPABILITIES_WAIT.with(|slot| slot.borrow().clone()),
        Step::Fetch(ticket) => {
            let promise = start_capabilities_fetch(session, ticket);
            CAPABILITIES_WAIT.with(|slot| *slot.borrow_mut() = Some(promise.clone()));
            Some(promise)
        }
    };
    if let Some(waiting) = waiting {
        // The promise only resolves (never rejects); the answer is read from the cache, so its value is not needed.
        let _ = JsFuture::from(waiting).await;
    }
    CAPABILITIES.with(|c| c.borrow().known())
}

/// Starts the fetch of `ticket` and its timeout, and returns the promise both settle (the first one wins).
fn start_capabilities_fetch(session: RwSignal<SessionState>, ticket: u32) -> js_sys::Promise {
    let wake: Rc<RefCell<Option<js_sys::Function>>> = Rc::new(RefCell::new(None));
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        *wake.borrow_mut() = Some(resolve);
    });
    let settle = {
        let wake = Rc::clone(&wake);
        Rc::new(move |outcome: Result<Capabilities, Failure>| {
            let counted =
                CAPABILITIES.with(|c| c.borrow_mut().settle(ticket, outcome, monotonic_ms()));
            if counted && let Some(resolve) = wake.borrow().as_ref() {
                // `call0` on a promise resolver cannot fail in a way a tile could act on; waiters then read the cache.
                let _ = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
            }
            if counted {
                tell_capabilities_watchers();
            }
        })
    };
    // One controller per fetch: the timeout aborts it, so a hung request never overlaps the retry that follows it.
    let controller = web_sys::AbortController::new().ok();
    let client = authed_client_abortable(
        session,
        controller.as_ref().map(web_sys::AbortController::signal),
    );
    {
        let settle = Rc::clone(&settle);
        spawn_local(async move {
            let outcome = match client
                .get::<serde_json::Value>(&GET_LIVE_CAPABILITIES, &[], &[])
                .await
            {
                Ok(document) => Ok(Capabilities::from_value(&document)),
                Err(error) => Err(Failure::of(&error)),
            };
            settle(outcome);
        });
    }
    spawn_local(async move {
        sleep_ms(CAPABILITIES_TIMEOUT_MS).await;
        // Settle first (the fetch's own report of the abort then counts for nothing), then release the connection.
        settle(Err(Failure::Transient));
        if let Some(controller) = &controller {
            controller.abort();
        }
    });
    promise
}

/// One tile's place among the HTTP live streams. Released once, by whichever comes first: `close_connection` (a stop
/// frees the slot at once) or the drop of the last holder (the backstop for a request that ends by itself).
struct HttpSlot {
    released: Rc<Cell<bool>>,
}

impl HttpSlot {
    fn take() -> Self {
        HTTP_OPEN.with(|n| n.set(n.get().saturating_add(1)));
        publish_count("data-http-open", http_open());
        Self {
            released: Rc::new(Cell::new(false)),
        }
    }

    /// A second handle to the same place: releasing either releases it, and only once.
    fn share(&self) -> Self {
        Self {
            released: Rc::clone(&self.released),
        }
    }

    fn release(&self) {
        if self.released.replace(true) {
            return;
        }
        HTTP_OPEN.with(|n| {
            debug_assert!(n.get() > 0, "an HTTP slot released that was never taken");
            n.set(n.get().saturating_sub(1));
        });
        publish_count("data-http-open", http_open());
    }
}

impl Drop for HttpSlot {
    fn drop(&mut self) {
        // Handles share the flag: the place is released when the first of them is dropped or told to, never twice.
        self.release();
    }
}

/// A live `run_ws` call: counted while it runs, on every way out of it.
struct WsSession;

impl WsSession {
    fn open() -> Self {
        WS_SESSIONS.with(|n| n.set(n.get().saturating_add(1)));
        publish_ws_sessions();
        Self
    }
}

impl Drop for WsSession {
    fn drop(&mut self) {
        WS_SESSIONS.with(|n| n.set(n.get().saturating_sub(1)));
        publish_ws_sessions();
    }
}

/// The number of WebSocket sessions that are running, for the `data-ws-sessions` attribute of the live section.
pub(crate) fn ws_sessions() -> usize {
    WS_SESSIONS.with(Cell::get)
}

/// Writes the count to the live section, if the page has one (the browser tests read it).
fn publish_ws_sessions() {
    if let Some(section) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(crate::tiles::hooks::PAGE))
    {
        let _ = section.set_attribute("data-ws-sessions", &ws_sessions().to_string());
    }
}

/// The HTTP streams that hold a slot, for the `data-http-open` attribute of the live section.
fn http_open() -> usize {
    HTTP_OPEN.with(Cell::get)
}

/// Writes `count` to attribute `name` of the live section, if the page has one (the browser tests read it).
fn publish_count(name: &str, count: usize) {
    if let Some(section) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(crate::tiles::hooks::PAGE))
    {
        let _ = section.set_attribute(name, &count.to_string());
    }
}

/// How one connection ended.
enum Outcome {
    /// Open the WebSocket instead, at once.
    UseWs,
    /// Try again after the server's `Retry-After` or the backoff, whichever is longer.
    Retry { after_secs: u32 },
    /// Never try again.
    Stop,
    /// The server answered `401` to the HTTP request: the session the connection was opened under is over, so the tile
    /// ends it (#647) and stops.
    SessionEnded,
    /// The server answered `403 csrf_failed` to the HTTP request: the CSRF key was rotated and the token the connection
    /// carried is stale. The tile re-fetches the bootstrap once and connects again (#666).
    CsrfStale,
    /// The stream ended after `media_ms` of media.
    Ended { reason: EndReason, media_ms: u64 },
}

struct Inner {
    video: HtmlVideoElement,
    camera: String,
    /// The page's session: a connection opened under one token ends only that session on a `401` ([`session_loop`]).
    session: RwSignal<SessionState>,
    status: RwSignal<Status>,
    transport_attr: RwSignal<&'static str>,
    transport: Cell<Transport>,
    /// The server refused HTTP for this tile (`403 transport_not_allowed`, `503 use_ws`): it uses the socket from now on.
    forced_ws: Cell<bool>,
    escalation: RefCell<Escalation>,
    backoff: RefCell<Backoff>,
    /// Bumped by every `start` and `stop`: work for an older generation is stale and ends itself.
    generation: Cell<u32>,
    running: Cell<bool>,
    abort: RefCell<Option<AbortController>>,
    socket: RefCell<Option<WebSocket>>,
    /// The open socket's shared state, so that a stop can settle the session that waits for it.
    ws: RefCell<Option<Rc<SocketShared>>>,
    pipe: RefCell<Option<Pipe>>,
    /// The HTTP slot the open request holds, so that `close_connection` frees it at once.
    http_slot: RefCell<Option<HttpSlot>>,
}

impl Inner {
    fn current(&self, generation: u32) -> bool {
        self.running.get() && self.generation.get() == generation
    }

    fn set_status(&self, status: Status) {
        // The page may be gone.
        let _ = self.status.try_set(status);
    }

    fn set_transport(&self, transport: Transport) {
        self.transport.set(transport);
        let _ = self.transport_attr.try_set(match transport {
            Transport::Http => "http",
            Transport::Ws => "ws",
        });
    }

    /// Closes the request, the socket and the media pipe of the connection that is open.
    fn close_connection(&self) {
        if let Some(controller) = self.abort.borrow_mut().take() {
            controller.abort();
        }
        if let Some(slot) = self.http_slot.borrow_mut().take() {
            slot.release();
        }
        // The session waits on a promise that only the socket's handlers resolve, and they are removed below: settle it
        // first, or `run_ws` never returns and its closures, socket and shared state are never freed.
        if let Some(shared) = self.ws.borrow_mut().take() {
            shared.finish(Outcome::Stop);
        }
        if let Some(socket) = self.socket.borrow_mut().take() {
            socket.set_onmessage(None);
            socket.set_onclose(None);
            socket.set_onerror(None);
            let _ = socket.close();
        }
        self.pipe.borrow_mut().take();
    }
}

/// One tile's (or the full-screen view's) live stream.
pub(crate) struct TileStream {
    inner: Rc<Inner>,
}

impl TileStream {
    /// A stream for `video` that asks for `profile` of `camera`, a camera that has a sub stream or not (a fallback never
    /// goes to a stream that is not there). Nothing is requested until [`TileStream::start`].
    pub(crate) fn new(
        video: HtmlVideoElement,
        camera: String,
        profile: Profile,
        has_sub: bool,
        session: RwSignal<SessionState>,
        status: RwSignal<Status>,
        transport_attr: RwSignal<&'static str>,
    ) -> Self {
        video.set_muted(true);
        let _ = video.set_attribute("playsinline", "");
        Self {
            inner: Rc::new(Inner {
                video,
                camera,
                session,
                status,
                transport_attr,
                transport: Cell::new(Transport::Ws),
                forced_ws: Cell::new(false),
                escalation: RefCell::new(if has_sub {
                    Escalation::new(profile)
                } else {
                    Escalation::new(profile).without_sub()
                }),
                backoff: RefCell::new(Backoff::new()),
                generation: Cell::new(0),
                running: Cell::new(false),
                abort: RefCell::new(None),
                socket: RefCell::new(None),
                ws: RefCell::new(None),
                pipe: RefCell::new(None),
                http_slot: RefCell::new(None),
            }),
        }
    }

    /// Opens the stream. Does nothing when it is open already.
    pub(crate) fn start(&self) {
        let inner = &self.inner;
        if inner.running.get() {
            return;
        }
        inner.running.set(true);
        let generation = inner.generation.get().wrapping_add(1);
        inner.generation.set(generation);
        inner.set_status(Status::Connecting);
        let inner = Rc::clone(inner);
        spawn_local(async move { session_loop(inner, generation).await });
    }

    /// Closes every request, socket and buffer of the stream. Does nothing when it is closed already.
    pub(crate) fn stop(&self) {
        let inner = &self.inner;
        if !inner.running.get() && inner.pipe.borrow().is_none() {
            return;
        }
        inner.running.set(false);
        inner.generation.set(inner.generation.get().wrapping_add(1));
        inner.close_connection();
        inner.set_status(Status::Stopped);
    }
}

impl Drop for TileStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The transport of the connection a tile opens next, or `None` when the tile was stopped while it waited for the
/// capabilities. The wait is the only await: the decision itself reads the page's counters at once, so the caller takes
/// its HTTP slot with nothing in between. The page is a `remote` client once HTTP was refused (`forced_ws`), and then the
/// answer is `ws` whatever the advice. Otherwise [`pick_transport_with`] decides: the server's `ws` advice always wins, its
/// `http` advice replaces what the page detects unless the page positively read HTTP/1.x (then it stays `ws`), and with
/// no advice only a multiplexed page opens HTTP. The server's sub-cap (#570) replaces the default budget where given.
async fn next_transport(inner: &Inner, generation: u32) -> Option<Transport> {
    let known = page_capabilities(inner.session).await;
    if !inner.current(generation) {
        return None;
    }
    let class = if inner.forced_ws.get() {
        Class::Remote
    } else {
        Class::Local
    };
    Some(pick_transport_with(
        page_protocol(),
        class,
        HTTP_OPEN.with(Cell::get),
        known,
    ))
}

/// Connects, reads until the stream ends, waits, and connects again, until the stream is stopped or cannot work.
async fn session_loop(inner: Rc<Inner>, generation: u32) {
    // Set while a `403 csrf_failed` was already recovered for the connection attempt that follows it (#666): one bootstrap
    // re-fetch and one new connection; a second `csrf_failed` in a row is final. Any other outcome clears it.
    let mut recovered = false;
    // The token the re-fetch of that recovery returned, for the one connection that follows it (one-shot, like
    // `fetch_media`'s repeat): after a refused adopt the page's token is not the one the cookie's session accepts.
    let mut refetched: Option<String> = None;
    loop {
        if !inner.current(generation) {
            return;
        }
        inner.set_status(Status::Connecting);
        // Decided afresh for every connection (a tile that lost HTTP room may get it back), and the HTTP slot is taken
        // below with no await between the decision and the take, so tiles that start together count each other.
        let Some(transport) = next_transport(&inner, generation).await else {
            return;
        };
        inner.set_transport(transport);
        let profile = inner.escalation.borrow().profile();
        // The session this connection is opened under, read now as `EventLink::open` reads it, never when the page was
        // built: a `401` that answers it ends this session and no newer sign-in (#647, #653).
        let opened_under = refetched.take().or_else(|| session_token(inner.session));
        let outcome = match transport {
            Transport::Http => {
                run_http(
                    &inner,
                    generation,
                    profile,
                    HttpSlot::take(),
                    opened_under.clone(),
                )
                .await
            }
            Transport::Ws => run_ws(&inner, generation, profile).await,
        };
        // A stop or a newer start owns the stream now.
        if !inner.current(generation) {
            return;
        }
        inner.close_connection();
        if !matches!(outcome, Outcome::CsrfStale) {
            recovered = false;
        }
        let wait_ms = match outcome {
            Outcome::CsrfStale => {
                let Some(fresh) =
                    csrf_step(&inner, generation, &mut recovered, opened_under.as_deref()).await
                else {
                    return;
                };
                // The connection is opened again at once, under the re-fetched token, which a `401` of it ends.
                refetched = Some(fresh);
                continue;
            }
            Outcome::UseWs => {
                inner.forced_ws.set(true);
                continue;
            }
            Outcome::Stop => {
                inner.set_status(Status::Failed);
                return;
            }
            Outcome::SessionEnded => {
                match auth_ended(&inner, generation, opened_under.as_deref()).await {
                    AuthEnd::Reconnect => continue,
                    AuthEnd::Over => return,
                }
            }
            Outcome::Retry { after_secs } => {
                // The backoff advances on every retry; the wait is the longer of it and the server's ask.
                retry_wait_ms(after_secs, jittered(&inner))
            }
            Outcome::Ended { reason, media_ms } => {
                inner.backoff.borrow_mut().connection_ended(media_ms);
                inner.escalation.borrow_mut().on_end(reason, monotonic_ms());
                if ends_session(reason) {
                    // The credential is gone: the session ends at once, not at the camera list's next refresh, unless the
                    // page's token moved since the connection opened (#662).
                    match auth_ended(&inner, generation, opened_under.as_deref()).await {
                        AuthEnd::Reconnect => continue,
                        AuthEnd::Over => return,
                    }
                }
                jittered(&inner)
            }
        };
        inner.set_status(Status::Retrying);
        sleep_ms(i32::try_from(wait_ms).unwrap_or(i32::MAX)).await;
    }
}

/// What the loop does after an auth end ([`auth_ended`]).
enum AuthEnd {
    /// Connect again at once, under the token the page has now.
    Reconnect,
    /// The loop ends: the session is over (the tile is `Failed`), or a stop or a newer start owns the stream now (its status is
    /// untouched).
    Over,
}

/// An auth end (`401`, or `wlnd`, `end` `auth` or close `4401`) of a connection opened under `opened_under` (#647, #662). Under
/// the page's current token (or with none) the session ends at once ([`end_session_from`]). Under another token the page's
/// token moved since (a same-session CSRF refresh, or a newer sign-in of the same user in another tab) and the tile cannot tell
/// which session was revoked: it re-checks the session through the hooked client, as `EventLink` does (#653,
/// [`TileAuthEnd`]). A `401` of the re-check ended the session, a valid answer reconnects, a failed one is retried after the
/// backoff. Every await is followed by the generation check: a stopped or restarted tile is not marked anything.
async fn auth_ended(inner: &Inner, generation: u32, opened_under: Option<&str>) -> AuthEnd {
    let (mut end, first) =
        TileAuthEnd::begin(opened_under, session_token(inner.session).as_deref());
    if first == TileAuth::EndSession {
        end_session_from(inner.session, opened_under);
        inner.set_status(Status::Failed);
        return AuthEnd::Over;
    }
    loop {
        let result = recheck_timed(inner.session).await;
        if !inner.current(generation) {
            return AuthEnd::Over;
        }
        match end.on_recheck(result, session_token(inner.session).as_deref()) {
            TileNext::Reconnect => return AuthEnd::Reconnect,
            TileNext::Over => {
                inner.set_status(Status::Failed);
                return AuthEnd::Over;
            }
            TileNext::Again => {
                inner.set_status(Status::Retrying);
                sleep_ms(i32::try_from(jittered(inner)).unwrap_or(i32::MAX)).await;
                if !inner.current(generation) {
                    return AuthEnd::Over;
                }
                end.recheck_again(session_token(inner.session).as_deref());
            }
        }
    }
}

/// The session re-check, raced against [`RECHECK_TIMEOUT_MS`] (a timeout is a failed re-check), as `EventLink` runs it:
/// whichever finishes first settles the answer and wakes the waiter, the other finds it settled and does nothing.
async fn recheck_timed(session: RwSignal<SessionState>) -> Recheck {
    let settled: Rc<Cell<Option<Recheck>>> = Rc::new(Cell::new(None));
    let wake: Rc<RefCell<Option<js_sys::Function>>> = Rc::new(RefCell::new(None));
    let waiting = js_sys::Promise::new(&mut |resolve, _reject| {
        *wake.borrow_mut() = Some(resolve);
    });
    let settle =
        |settled: &Cell<Option<Recheck>>, wake: &RefCell<Option<js_sys::Function>>, result| {
            if settled.get().is_none() {
                settled.set(Some(result));
                if let Some(resolve) = wake.borrow().as_ref() {
                    let _ = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
                }
            }
        };
    {
        let (settled, wake) = (Rc::clone(&settled), Rc::clone(&wake));
        spawn_local(async move {
            let result = recheck_session(session).await;
            settle(&settled, &wake, result);
        });
    }
    {
        let (settled, wake) = (Rc::clone(&settled), Rc::clone(&wake));
        spawn_local(async move {
            sleep_ms(RECHECK_TIMEOUT_MS).await;
            settle(&settled, &wake, Recheck::Failed);
        });
    }
    let _ = JsFuture::from(waiting).await;
    settled.get().unwrap_or(Recheck::Failed)
}

/// The recovery of a connection opened under `opened_under` and refused `403 csrf_failed` (#666): one bootstrap re-fetch and
/// one new connection (`recovered`, set here, is cleared by the loop on any other outcome); a second `csrf_failed` in a row is
/// final. `Some`: connect again once, under this re-fetched token. `None`: the loop ends, with the stream `Failed` when the
/// refusal is final, and with its status untouched when a stop or a newer start owns the stream now, which is checked after
/// the await, before the shared status is written (#672).
async fn csrf_step(
    inner: &Inner,
    generation: u32,
    recovered: &mut bool,
    opened_under: Option<&str>,
) -> Option<String> {
    let fresh = if *recovered {
        None
    } else {
        *recovered = true;
        recover_tile_token(inner, opened_under).await
    };
    if !inner.current(generation) {
        return None;
    }
    if fresh.is_none() {
        inner.set_status(Status::Failed);
    }
    fresh
}

/// The one bootstrap re-fetch for a connection opened under `opened_under` and refused `403 csrf_failed` (#666). `Some`: the
/// re-fetched token, which the stream connects again with; `None`: it cannot (the session ended or the re-fetch failed).
/// [`csrf_step`] checks that the stream is still its own before it acts on either.
async fn recover_tile_token(inner: &Inner, opened_under: Option<&str>) -> Option<String> {
    match authed_client(inner.session)
        .recover_csrf(opened_under)
        .await
    {
        Recovery::Fresh(fresh) => Some(fresh.expose().to_owned()),
        Recovery::SessionEnded | Recovery::Failed => None,
    }
}

/// The next backoff delay, jittered with `Math.random`.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Math.random() is in [0, 1), so the product is in [0, 1000)"
)]
fn jittered(inner: &Inner) -> u32 {
    let jitter = (js_sys::Math::random() * 1000.0) as u32;
    inner.backoff.borrow_mut().next_delay_ms(jitter)
}

/// The URL (origin-relative) of a tile's live stream: a bad camera id builds nothing.
fn live_url(which: LiveStream, camera: &str, profile: Profile) -> Option<String> {
    live_stream_url(which, camera, profile.stream.query(), profile.mode.query()).ok()
}

// ---- HTTP ---------------------------------------------------------------------------------------------------------

/// The `fetch` options of a live request: same origin, same-origin credentials, no redirect, the CSRF header of the
/// session (ADR 0008 section 6: HTTP routes need it for a cookie caller) and the abort signal that closes it.
pub(crate) fn request_init(controller: &AbortController, csrf: Option<String>) -> RequestInit {
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_mode(RequestMode::SameOrigin);
    init.set_credentials(RequestCredentials::SameOrigin);
    init.set_redirect(RequestRedirect::Error);
    init.set_signal(Some(&controller.signal()));
    if let Some(token) = csrf
        && let Ok(headers) = web_sys::Headers::new()
        && headers.set(CSRF_HEADER, &token).is_ok()
    {
        init.set_headers(&headers);
    }
    init
}

/// `slot` is this stream's place among the page's HTTP streams, held until it returns.
async fn run_http(
    inner: &Rc<Inner>,
    generation: u32,
    profile: Profile,
    slot: HttpSlot,
    opened_under: Option<String>,
) -> Outcome {
    // Two handles of one place: `close_connection` releases it at once, and the drop at return is the backstop.
    *inner.http_slot.borrow_mut() = Some(slot.share());
    let _slot = slot;
    let (Some(url), Some(window)) = (
        live_url(LiveStream::Http, &inner.camera, profile),
        web_sys::window(),
    ) else {
        return Outcome::Stop;
    };
    let Ok(controller) = AbortController::new() else {
        return Outcome::Stop;
    };
    let init = request_init(&controller, opened_under);
    *inner.abort.borrow_mut() = Some(controller);
    let response = JsFuture::from(window.fetch_with_str_and_init(&url, &init)).await;
    if !inner.current(generation) {
        return Outcome::Stop;
    }
    let Some(response) = response
        .ok()
        .and_then(|v| v.dyn_into::<web_sys::Response>().ok())
    else {
        return lost(0);
    };
    let status = response.status();
    if status != 200 {
        return refused(&response).await;
    }
    let mime = response.headers().get("content-type").ok().flatten();
    let (Some(mime), Some(body)) = (mime, response.body()) else {
        return lost(0);
    };
    if !inner.current(generation) {
        return Outcome::Stop;
    }
    let Some(pipe) = Pipe::new(&inner.video, &mime) else {
        return Outcome::Stop;
    };
    *inner.pipe.borrow_mut() = Some(pipe);
    let reader: ReadableStreamDefaultReader = body.get_reader().unchecked_into();
    let mut boxes = BoxReader::new();
    let mut media = MediaClock::new();
    loop {
        let read = JsFuture::from(reader.read()).await;
        if !inner.current(generation) {
            return Outcome::Stop;
        }
        let Some((done, bytes)) = read.ok().map(|r| read_result(&r)) else {
            break;
        };
        if done {
            break;
        }
        let pushed = boxes.push(&bytes);
        for unit in pushed.units {
            media.unit(&unit, monotonic_ms());
            if !feed(inner, unit) {
                return lost(media.elapsed(monotonic_ms()));
            }
        }
        if let Some(ended) = pushed.ended {
            return Outcome::Ended {
                reason: ended.reason,
                media_ms: media.elapsed(monotonic_ms()),
            };
        }
    }
    Outcome::Ended {
        reason: boxes.finish().reason,
        media_ms: media.elapsed(monotonic_ms()),
    }
}

/// Reads `{done, value}` of a `ReadableStreamDefaultReader.read()` result.
fn read_result(result: &wasm_bindgen::JsValue) -> (bool, Vec<u8>) {
    let done = js_sys::Reflect::get(result, &"done".into())
        .ok()
        .and_then(|d| d.as_bool())
        .unwrap_or(true);
    let bytes = js_sys::Reflect::get(result, &"value".into())
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Uint8Array>().ok())
        .map_or_default(|a| a.to_vec());
    (done, bytes)
}

/// The `code` of the error body and the raw `Retry-After` of a non-200 answer. The error body is read only up to
/// [`MAX_BODY`], like every other API response (`web.rs`): over it, or of a length the answer does not declare, the
/// status alone decides.
pub(crate) async fn read_refusal(response: &web_sys::Response) -> (Option<String>, Option<String>) {
    let declared_too_large = response
        .headers()
        .get("content-length")
        .ok()
        .flatten()
        .is_some_and(|len| len.parse::<usize>().is_ok_and(|n| n > MAX_BODY));
    let code = match response.array_buffer() {
        Ok(promise) if !declared_too_large => JsFuture::from(promise).await.ok().and_then(|b| {
            let bytes = js_sys::Uint8Array::new(&b);
            if usize::try_from(bytes.length()).map_or(true, |n| n > MAX_BODY) {
                None
            } else {
                parse_error_code(&bytes.to_vec())
            }
        }),
        Ok(_) | Err(_) => None,
    };
    let retry_after = response.headers().get("retry-after").ok().flatten();
    (code, retry_after)
}

/// What a non-200 answer means (`stream::plan::answer`).
async fn refused(response: &web_sys::Response) -> Outcome {
    let (code, retry_after) = read_refusal(response).await;
    if media_csrf_stale(response.status(), code.as_deref()) {
        return Outcome::CsrfStale;
    }
    let retry_after = retry_after.as_deref().and_then(parse_retry_after);
    match answer(response.status(), code.as_deref(), retry_after) {
        Answer::UseWs => Outcome::UseWs,
        Answer::Retry { after_secs } => Outcome::Retry { after_secs },
        Answer::SessionEnded => Outcome::SessionEnded,
        // `Stream` cannot come back for a non-200; every other answer is final.
        Answer::Stream | Answer::Refused(_) => Outcome::Stop,
    }
}

fn lost(media_ms: u64) -> Outcome {
    Outcome::Ended {
        reason: EndReason::SourceLost,
        media_ms,
    }
}

/// Hands a unit to the media pipe. `false` when the pipe has failed (the stream is then restarted).
fn feed(inner: &Inner, unit: Unit) -> bool {
    let is_fragment = !unit.is_init();
    let ok = inner
        .pipe
        .borrow()
        .as_ref()
        .is_some_and(|pipe| pipe.push(unit));
    if ok && is_fragment {
        inner.set_status(Status::Playing);
    }
    ok
}

// ---- WebSocket ----------------------------------------------------------------------------------------------------

/// What the socket's handlers share with the task that waits for its end.
struct SocketShared {
    session: RefCell<Session>,
    done: RefCell<Latch<Outcome>>,
    resolve: RefCell<Option<js_sys::Function>>,
    media: RefCell<MediaClock>,
}

impl SocketShared {
    fn finish(&self, outcome: Outcome) {
        if !self.done.borrow_mut().settle(outcome) {
            return;
        }
        if let Some(resolve) = self.resolve.borrow_mut().take() {
            let _ = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
        }
    }
}

async fn run_ws(inner: &Rc<Inner>, generation: u32, profile: Profile) -> Outcome {
    let _session = WsSession::open();
    let Some(path) = live_url(LiveStream::Ws, &inner.camera, profile) else {
        return Outcome::Stop;
    };
    let Some(url) = page_origin().and_then(|(protocol, host)| ws_url(&protocol, &host, &path))
    else {
        return Outcome::Stop;
    };
    let Ok(socket) = WebSocket::new_with_str(&url, SUBPROTOCOL) else {
        return lost(0);
    };
    socket.set_binary_type(BinaryType::Arraybuffer);
    let shared = Rc::new(SocketShared {
        session: RefCell::new(Session::new()),
        done: RefCell::new(Latch::new()),
        resolve: RefCell::new(None),
        media: RefCell::new(MediaClock::new()),
    });
    *inner.ws.borrow_mut() = Some(Rc::clone(&shared));
    let waiting = js_sys::Promise::new(&mut |resolve, _reject| {
        *shared.resolve.borrow_mut() = Some(resolve);
    });

    let on_message = {
        let (inner, shared, socket) = (Rc::clone(inner), Rc::clone(&shared), socket.clone());
        Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            if !inner.current(generation) {
                shared.finish(Outcome::Stop);
                return;
            }
            let data = event.data();
            let outcome = if let Some(text) = data.dyn_ref::<js_sys::JsString>() {
                // Over the bound: refused before it is copied into the module's memory (a code unit is at least one
                // byte of UTF-8, so a longer string is over the bound whatever it holds).
                let len = usize::try_from(text.length()).unwrap_or(usize::MAX);
                let e = if len > MAX_TEXT {
                    shared.session.borrow_mut().on_text_too_large(len)
                } else {
                    let text = String::from(text.clone());
                    shared.session.borrow_mut().on_text(&text)
                };
                handle_socket_event(&inner, &shared, e)
            } else if data.is_instance_of::<js_sys::ArrayBuffer>() {
                // Over the bound: refused before it is copied into the module's memory.
                let size = js_sys::ArrayBuffer::from(data.clone()).byte_length();
                if usize::try_from(size).map_or(true, |n| n > MAX_BOX) {
                    Some(lost(shared.media.borrow().elapsed(monotonic_ms())))
                } else {
                    let bytes = js_sys::Uint8Array::new(&data).to_vec();
                    let e = shared.session.borrow_mut().on_binary(bytes);
                    handle_socket_event(&inner, &shared, e)
                }
            } else {
                None
            };
            if let Some(outcome) = outcome {
                shared.finish(outcome);
                let _ = socket.close();
            }
        })
    };
    let on_close = {
        let shared = Rc::clone(&shared);
        Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
            let ended = shared.session.borrow().on_close(event.code());
            let media_ms = shared.media.borrow().elapsed(monotonic_ms());
            shared.finish(Outcome::Ended {
                reason: ended.reason,
                media_ms,
            });
        })
    };
    socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    *inner.socket.borrow_mut() = Some(socket.clone());

    let _ = JsFuture::from(waiting).await;

    socket.set_onmessage(None);
    socket.set_onclose(None);
    let _ = socket.close();
    release_slots(inner, &socket, &shared);
    let outcome = shared.done.borrow_mut().take();
    outcome.unwrap_or(Outcome::Stop)
}

/// Clears the stream's socket and shared-state slots, only if they are this task's own: a stop and a start while the task
/// waited have put a newer connection's socket and state there.
fn release_slots(inner: &Inner, socket: &WebSocket, shared: &Rc<SocketShared>) {
    {
        let mut slot = inner.socket.borrow_mut();
        if slot.as_ref().is_some_and(|s| s == socket) {
            slot.take();
        }
    }
    let mut slot = inner.ws.borrow_mut();
    if slot.as_ref().is_some_and(|s| Rc::ptr_eq(s, shared)) {
        slot.take();
    }
}

/// Acts on one message of the socket. `Some(outcome)` when the connection is over.
fn handle_socket_event(inner: &Inner, shared: &SocketShared, event: Event) -> Option<Outcome> {
    match event {
        Event::Info(info) => match Pipe::new(&inner.video, &info.mime) {
            Some(pipe) => {
                *inner.pipe.borrow_mut() = Some(pipe);
                None
            }
            None => Some(Outcome::Stop),
        },
        Event::Unit(unit) => {
            shared.media.borrow_mut().unit(&unit, monotonic_ms());
            if feed(inner, unit) {
                None
            } else {
                Some(lost(shared.media.borrow().elapsed(monotonic_ms())))
            }
        }
        Event::Ended(ended) => Some(Outcome::Ended {
            reason: ended.reason,
            media_ms: shared.media.borrow().elapsed(monotonic_ms()),
        }),
        Event::Nothing => None,
    }
}

// ---- The media pipe -----------------------------------------------------------------------------------------------

/// Everything the media pipe's callbacks share.
struct PipeShared {
    video: HtmlVideoElement,
    media_source: MediaSource,
    mime: String,
    source_buffer: RefCell<Option<SourceBuffer>>,
    queue: RefCell<AppendQueue>,
    opened: Cell<bool>,
    failed: Cell<bool>,
    ticks: Cell<u32>,
    /// The newest buffered end at the live-edge policy's last seek (#685, not a seek target): it does not seek again until
    /// that end moves.
    edge: Cell<EdgeMemory>,
}

/// A `MediaSource` attached to a `<video>`, its `SourceBuffer`, the bounded queue in front of it and the live-edge
/// timer. Dropping it detaches everything.
struct Pipe {
    shared: Rc<PipeShared>,
    url: String,
    timer: Option<i32>,
    _on_open: Closure<dyn FnMut()>,
    _on_update: Closure<dyn FnMut()>,
    _on_tick: Closure<dyn FnMut()>,
    _on_error: Closure<dyn FnMut()>,
}

impl Pipe {
    /// A pipe for `mime`, attached to `video`; `None` when the browser has no `MediaSource` or cannot play `mime`.
    fn new(video: &HtmlVideoElement, mime: &str) -> Option<Self> {
        if !MediaSource::is_type_supported(mime) {
            return None;
        }
        let media_source = MediaSource::new().ok()?;
        let url = web_sys::Url::create_object_url_with_source(&media_source).ok()?;
        let shared = Rc::new(PipeShared {
            video: video.clone(),
            media_source,
            mime: mime.to_owned(),
            source_buffer: RefCell::new(None),
            queue: RefCell::new(AppendQueue::new()),
            opened: Cell::new(false),
            failed: Cell::new(false),
            ticks: Cell::new(0),
            edge: Cell::new(EdgeMemory::default()),
        });
        let on_update = {
            let shared = Rc::clone(&shared);
            Closure::<dyn FnMut()>::new(move || pump(&shared))
        };
        // A `SourceBuffer` or `<video>` error ends the stream: the next push finds the pipe failed and the session loop
        // reconnects, rather than the tile freezing on its last frame with the stream counted as playing.
        let on_error = {
            let shared = Rc::clone(&shared);
            Closure::<dyn FnMut()>::new(move || shared.failed.set(true))
        };
        let on_open = {
            let shared = Rc::clone(&shared);
            let on_error_fn: js_sys::Function = on_error
                .as_ref()
                .unchecked_ref::<js_sys::Function>()
                .clone();
            let update: js_sys::Function = on_update
                .as_ref()
                .unchecked_ref::<js_sys::Function>()
                .clone();
            Closure::<dyn FnMut()>::new(move || {
                shared.opened.set(true);
                if shared.source_buffer.borrow().is_none() {
                    match shared.media_source.add_source_buffer(&shared.mime) {
                        Ok(buffer) => {
                            buffer.set_mode(SourceBufferAppendMode::Segments);
                            buffer.set_onupdateend(Some(&update));
                            buffer.set_onerror(Some(&on_error_fn));
                            *shared.source_buffer.borrow_mut() = Some(buffer);
                        }
                        Err(_) => shared.failed.set(true),
                    }
                }
                pump(&shared);
            })
        };
        let on_tick = {
            let shared = Rc::clone(&shared);
            Closure::<dyn FnMut()>::new(move || tick(&shared))
        };
        shared
            .media_source
            .set_onsourceopen(Some(on_open.as_ref().unchecked_ref()));
        video.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        video.set_src(&url);
        let timer = web_sys::window().and_then(|w| {
            w.set_interval_with_callback_and_timeout_and_arguments_0(
                on_tick.as_ref().unchecked_ref(),
                POLL_MS,
            )
            .ok()
        });
        Some(Self {
            shared,
            url,
            timer,
            _on_open: on_open,
            _on_update: on_update,
            _on_tick: on_tick,
            _on_error: on_error,
        })
    }

    /// Queues a unit and appends if the buffer is idle. `false` when the pipe has failed.
    fn push(&self, unit: Unit) -> bool {
        if self.shared.failed.get() {
            return false;
        }
        self.shared.queue.borrow_mut().push(unit);
        pump(&self.shared);
        !self.shared.failed.get()
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if let (Some(timer), Some(window)) = (self.timer, web_sys::window()) {
            window.clear_interval_with_handle(timer);
        }
        // Handlers off first: detaching the video below must not report an error of its own.
        self.shared.video.set_onerror(None);
        self.shared.media_source.set_onsourceopen(None);
        if let Some(buffer) = self.shared.source_buffer.borrow().as_ref() {
            buffer.set_onupdateend(None);
            buffer.set_onerror(None);
        }
        let _ = web_sys::Url::revoke_object_url(&self.url);
        // Detach the video: the stream is closed, the element keeps no stale source.
        self.shared.video.remove_attribute("src").ok();
        self.shared.video.load();
    }
}

/// Appends the next queued unit when the buffer is free.
fn pump(shared: &PipeShared) {
    if shared.failed.get() || !shared.opened.get() {
        return;
    }
    let buffer_ref = shared.source_buffer.borrow();
    let Some(buffer) = buffer_ref.as_ref() else {
        return;
    };
    if buffer.updating() || shared.media_source.ready_state() != MediaSourceReadyState::Open {
        return;
    }
    let Some(mut unit) = shared.queue.borrow_mut().pop() else {
        return;
    };
    // A refused append (a full buffer, a bad segment) ends the stream; the session loop reconnects.
    if buffer.append_buffer_with_u8_array(&mut unit.bytes).is_err() {
        shared.failed.set(true);
    }
}

/// The live-edge policy, every [`POLL_MS`]; and every [`TRIM_EVERY_MS`] the removal of old media.
fn tick(shared: &PipeShared) {
    let video = &shared.video;
    let current = video.current_time();
    let ranges = video.buffered();
    let buffered: Vec<(f64, f64)> = (0..ranges.length())
        .filter_map(|i| Some((ranges.start(i).ok()?, ranges.end(i).ok()?)))
        .collect();
    let (decision, memory) = decide_remembering(shared.edge.get(), current, &buffered);
    shared.edge.set(memory);
    if let Some(target) = decision.seek_to {
        video.set_current_time(target);
    }
    if (video.playback_rate() - decision.rate).abs() > 1e-6 {
        video.set_playback_rate(decision.rate);
    }
    // Autoplay is allowed for a muted video, but a browser may still have paused it: play whenever there is data.
    if video.paused()
        && video.ready_state() >= 2
        && let Ok(promise) = video.play()
    {
        spawn_local(async move {
            let _ = JsFuture::from(promise).await;
        });
    }
    let ticks = shared.ticks.get().wrapping_add(1);
    shared.ticks.set(ticks);
    let every = u32::try_from(TRIM_EVERY_MS / POLL_MS).unwrap_or(100).max(1);
    if ticks.is_multiple_of(every)
        && let Some(end) = trim_before(current, buffered.last().map(|&(_, e)| e))
        && let Some(buffer) = shared.source_buffer.borrow().as_ref()
        && !buffer.updating()
    {
        let _ = buffer.remove(0.0, end);
    }
}
