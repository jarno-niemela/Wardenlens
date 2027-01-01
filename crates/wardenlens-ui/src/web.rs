//! Browser-only code: the `fetch` transport and document access. Compiled for `wasm32` only.

use js_sys::Uint8Array;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Headers, ReferrerPolicy, RequestCredentials, RequestInit, RequestMode, RequestRedirect,
};

use crate::api::client::{MAX_BODY, Request, Response, Transport, TransportError};
use crate::api::resilience::Sleeper;
use crate::layout::Viewport;
use crate::routes::same_address;
use crate::theme::Theme;

/// The same-origin `fetch` transport: `mode: "same-origin"` (a cross-origin URL is refused by the browser, so the
/// request can never leave the origin), `credentials: "same-origin"` and `redirect: "error"` (a redirect is a failure,
/// never followed to another place).
#[derive(Debug, Clone, Copy, Default)]
pub struct FetchTransport;

impl Transport for FetchTransport {
    async fn send(&self, req: Request) -> Result<Response, TransportError> {
        send_fetch(req, None).await
    }
}

/// The same `fetch` transport, tied to an `AbortSignal` (#717): when the signal's controller aborts, the request ends at
/// once (as a network error) and its connection is released. For a call whose caller gives up on a timeout, so a hung
/// request never outlives the wait for it. Without a signal (`None`) it is [`FetchTransport`].
#[derive(Debug, Clone)]
pub(crate) struct AbortableFetchTransport {
    signal: Option<web_sys::AbortSignal>,
}

impl AbortableFetchTransport {
    /// A transport whose requests end when `signal`'s controller aborts.
    #[must_use]
    pub(crate) fn new(signal: Option<web_sys::AbortSignal>) -> Self {
        Self { signal }
    }
}

impl Transport for AbortableFetchTransport {
    async fn send(&self, req: Request) -> Result<Response, TransportError> {
        send_fetch(req, self.signal.as_ref()).await
    }
}

/// One request through the browser's `fetch`, ended early by `signal` when given.
async fn send_fetch(
    req: Request,
    signal: Option<&web_sys::AbortSignal>,
) -> Result<Response, TransportError> {
    let window = web_sys::window().ok_or(TransportError::Network)?;
    let init = RequestInit::new();
    init.set_method(req.method.as_str());
    init.set_mode(RequestMode::SameOrigin);
    init.set_credentials(RequestCredentials::SameOrigin);
    init.set_redirect(RequestRedirect::Error);
    // The page has `Referrer-Policy: no-referrer`. With it a browser that follows the Fetch standard (Safari, every browser on
    // an iPhone) sends `Origin: null` for a changing request, which the server refuses (#919). "Append a request `Origin`
    // header", https://fetch.spec.whatwg.org/#append-a-request-origin-header: "Otherwise, if request's method is neither `GET`
    // nor `HEAD`, then: If request's mode is not "cors", then switch on request's referrer policy: "no-referrer": Set
    // serializedOrigin to `null`. [...] "same-origin": If request's origin is not same origin with request's current URL's
    // origin, then set serializedOrigin to `null`." Chrome sends the real origin either way.
    init.set_referrer_policy(ReferrerPolicy::SameOrigin);
    let headers = Headers::new().map_err(|_| TransportError::Network)?;
    for (name, value) in &req.headers {
        headers
            .set(name, value)
            .map_err(|_| TransportError::Network)?;
    }
    init.set_headers(&headers);
    if let Some(signal) = signal {
        init.set_signal(Some(signal));
    }
    if let Some(body) = &req.body {
        init.set_body(&Uint8Array::from(body.as_slice()));
    }
    let promise = window.fetch_with_str_and_init(&req.url, &init);
    let value = JsFuture::from(promise)
        .await
        .map_err(|_| TransportError::Network)?;
    let response: web_sys::Response = value.dyn_into().map_err(|_| TransportError::Network)?;
    // Refuse an oversized body from its declared length before reading it, and again from the bytes read.
    if let Ok(Some(len)) = response.headers().get("content-length")
        && len.parse::<usize>().is_ok_and(|n| n > MAX_BODY)
    {
        return Err(TransportError::TooLarge);
    }
    let buffer = JsFuture::from(
        response
            .array_buffer()
            .map_err(|_| TransportError::Network)?,
    )
    .await
    .map_err(|_| TransportError::Network)?;
    let bytes = Uint8Array::new(&buffer);
    if usize::try_from(bytes.length()).map_or(true, |n| n > MAX_BODY) {
        return Err(TransportError::TooLarge);
    }
    Ok(Response {
        status: response.status(),
        body: bytes.to_vec(),
        retry_after: response.headers().get("retry-after").ok().flatten(),
    })
}

/// The browser timer behind `resilience::Sleeper`: resolves after `secs` seconds. A window that is not there, which no
/// browser page lacks, resolves at once, so a retry is never stuck.
#[derive(Debug, Clone, Copy, Default)]
pub struct BrowserSleeper;

impl Sleeper for BrowserSleeper {
    async fn sleep(&self, secs: u32) {
        sleep_ms(i32::try_from(secs.saturating_mul(1000)).unwrap_or(i32::MAX)).await;
    }
}

/// Resolves after `millis` milliseconds (at once for a window that is not there, or a timer the browser refuses, so a
/// caller is never stuck).
pub async fn sleep_ms(millis: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        // `call0` on a promise resolver does not throw; the result carries nothing to act on.
        let resolve_now = || {
            let _ = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
        };
        let Some(window) = web_sys::window() else {
            resolve_now();
            return;
        };
        // A refused timer would leave the promise pending for ever and the retry hung: resolve at once instead.
        if window
            .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, millis)
            .is_err()
        {
            resolve_now();
        }
    });
    // The promise only resolves (it is never rejected), so the await has no error to report.
    let _ = JsFuture::from(promise).await;
}

/// Applies the theme to the document element's `data-theme` attribute. Failures are ignored: the theme is cosmetic.
pub fn apply_theme(theme: Theme) {
    let Some(root) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    else {
        return;
    };
    let _ = match theme.attribute() {
        Some(value) => root.set_attribute("data-theme", value),
        None => root.remove_attribute("data-theme"),
    };
}

/// Calls `on_size` with the content size of an element now and whenever it changes (a `ResizeObserver`). Dropping the
/// value stops the observation, so keep it for as long as the element lives. Pure layout lives in `crate::layout`;
/// this is only the measurement.
pub struct SizeObserver {
    observer: web_sys::ResizeObserver,
    _callback: Closure<dyn FnMut(js_sys::Array)>,
}

impl SizeObserver {
    /// Starts observing `element`; `None` when the browser refuses a `ResizeObserver`.
    pub fn new(element: &web_sys::Element, on_size: impl Fn(Viewport) + 'static) -> Option<Self> {
        // The content box of the observed element, which is fractional: `Viewport::from_css` rounds it DOWN, so a
        // size such as 319.9 never counts as 320. (`clientWidth` rounds to nearest.)
        let callback = Closure::<dyn FnMut(js_sys::Array)>::new(move |entries: js_sys::Array| {
            let Ok(entry) = entries.get(0).dyn_into::<web_sys::ResizeObserverEntry>() else {
                return;
            };
            let rect = entry.content_rect();
            if let Some(viewport) = Viewport::from_css(rect.width(), rect.height()) {
                on_size(viewport);
            }
        });
        let observer = web_sys::ResizeObserver::new(callback.as_ref().unchecked_ref()).ok()?;
        observer.observe(element);
        Some(Self {
            observer,
            _callback: callback,
        })
    }
}

impl Drop for SizeObserver {
    fn drop(&mut self) {
        self.observer.disconnect();
    }
}

/// Sets a CSS property (a custom property such as `--live-columns`) on an element through the CSSOM. The CSP forbids
/// a `style` attribute but allows this (ADR 0010 section 5). A refusal is ignored: the value only styles.
pub fn set_css_property(element: &web_sys::Element, name: &str, value: &str) {
    if let Some(html) = element.dyn_ref::<web_sys::HtmlElement>() {
        let _ = html.style().set_property(name, value);
    }
}

/// The camera id of the tile that holds `target` (a focus or key event's target), when `target` is that tile's open link (#619).
pub fn tile_link_camera(target: Option<web_sys::EventTarget>) -> Option<String> {
    let element = target?.dyn_into::<web_sys::Element>().ok()?;
    if !element
        .class_list()
        .contains(crate::tiles::hooks::OPEN_CLASS)
    {
        return None;
    }
    element
        .closest(&format!(".{}", crate::tiles::hooks::TILE_CLASS))
        .ok()??
        .get_attribute("data-camera-id")
}

/// Whether the event target is `grid` or a node inside it.
#[must_use]
pub fn target_in(grid: &web_sys::Element, target: Option<web_sys::EventTarget>) -> bool {
    target
        .and_then(|t| t.dyn_into::<web_sys::Node>().ok())
        .is_some_and(|node| grid.contains(Some(&node)))
}

/// Moves focus to the open link of the tile of camera `id` inside `grid`. The tile is found by walking the grid's tiles, so an id
/// never becomes part of a selector. Returns whether a link took the focus call.
pub fn focus_tile_link(grid: &web_sys::Element, id: &str) -> bool {
    let tiles = grid.get_elements_by_class_name(crate::tiles::hooks::TILE_CLASS);
    for i in 0..tiles.length() {
        let Some(tile) = tiles.item(i) else {
            continue;
        };
        if tile.get_attribute("data-camera-id").as_deref() != Some(id) {
            continue;
        }
        let link = tile
            .query_selector(&format!(".{}", crate::tiles::hooks::OPEN_CLASS))
            .ok()
            .flatten()
            .and_then(|l| l.dyn_into::<web_sys::HtmlElement>().ok());
        if let Some(link) = link {
            return link.focus().is_ok();
        }
    }
    false
}

/// Whether focus left `grid` for good: it went to an element outside it, or to nothing while the document's focused element is no
/// longer inside it (a window that merely lost focus keeps its focused element, and the grid keeps its place).
pub fn focus_left_grid(grid: &web_sys::Element, to: Option<web_sys::EventTarget>) -> bool {
    let inside = |node: &web_sys::Node| grid.contains(Some(node));
    match to.and_then(|t| t.dyn_into::<web_sys::Node>().ok()) {
        Some(node) => !inside(&node),
        None => !web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.active_element())
            .is_some_and(|a| inside(&a)),
    }
}

/// Whether focus arrived on `target` from an element that follows its grid in the document. `from` is the focus event's related
/// target. With Shift+Tab held down that is a backwards entry into the grid.
pub fn focus_came_from_after(
    from: Option<web_sys::EventTarget>,
    target: Option<web_sys::EventTarget>,
) -> bool {
    let (Some(from), Some(target)) = (
        from.and_then(|t| t.dyn_into::<web_sys::Node>().ok()),
        target.and_then(|t| t.dyn_into::<web_sys::Element>().ok()),
    ) else {
        return false;
    };
    let Some(grid) = target
        .closest(&format!("#{}", crate::tiles::hooks::GRID))
        .ok()
        .flatten()
    else {
        return false;
    };
    // `from.compareDocumentPosition(grid)`: the grid PRECEDING (2) `from` and `from` not an ancestor (CONTAINS, 8) of it.
    let position = from.compare_document_position(&grid);
    position & web_sys::Node::DOCUMENT_POSITION_PRECEDING != 0
        && position & web_sys::Node::DOCUMENT_POSITION_CONTAINS == 0
        && !grid.contains(Some(&from))
}

/// Whether `element` has the focus.
pub fn has_focus(element: &web_sys::Element) -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .is_some_and(|a| a.is_same_node(Some(element)))
}

/// Focuses `element` where it is: the page does not scroll to it.
pub fn focus_in_place(element: &web_sys::HtmlElement) {
    let options = web_sys::FocusOptions::new();
    options.set_prevent_scroll(true);
    let _ = element.focus_with_options(&options);
}

/// Whether focus is on the page itself (no element holds it): the document's body, or nothing.
pub fn focus_on_page() -> bool {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return false;
    };
    match document.active_element() {
        None => true,
        Some(a) => {
            document.body().is_some_and(|b| a.is_same_node(Some(&b))) || a.tag_name() == "HTML"
        }
    }
}

/// The current time, UTC Unix milliseconds.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "Date.now() is a finite integer-valued number far below 2^63"
)]
pub fn now_ms() -> i64 {
    js_sys::Date::now().floor() as i64
}

/// The offset of the browser's time zone from UTC at the UTC instant `utc_ms`, milliseconds (east of UTC positive): the one
/// place the host's zone is read (task #310; `crate::day::Zone`). It is `Date.getTimezoneOffset` of that instant, so it follows
/// the zone's own summer-time rules, and it is `0` for an instant a `Date` cannot hold.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "utc_ms is bounded by the accepted wall-clock range (about 2^42), exact in an f64; the offset is a few thousand minutes, rounded and finite"
)]
pub fn zone_offset_ms(utc_ms: i64) -> i64 {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(utc_ms as f64));
    let minutes = date.get_timezone_offset();
    if minutes.is_finite() {
        // `getTimezoneOffset` is minutes west of UTC; the offset is east.
        (-minutes * 60_000.0).round() as i64
    } else {
        0
    }
}

/// Sets (`Some`) or removes (`None`) the readiness attribute `data-wl-ready` on the document element (`crate::ready`,
/// ADR 0011 section 5 item 6). A refusal is ignored: the attribute only tells the browser tests that the page is done,
/// and a page that cannot set it makes them fail with its name.
pub fn set_ready(value: Option<&str>) {
    let Some(root) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    else {
        return;
    };
    let _ = match value {
        Some(route) => root.set_attribute(crate::ready::ATTRIBUTE, route),
        None => root.remove_attribute(crate::ready::ATTRIBUTE),
    };
}

/// Runs `then` after `frames` animation frames (a count, not a time); at once for 0. A browser that refuses the
/// request, which none does, never runs it.
pub fn after_frames(frames: u32, then: impl FnOnce() + 'static) {
    if frames == 0 {
        then();
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    // `once_into_js` frees the closure when it has run.
    let next = Closure::once_into_js(move || after_frames(frames.saturating_sub(1), then));
    let _ = window.request_animation_frame(next.unchecked_ref());
}

/// The address bar's full path: pathname, search and hash (empty when there is no window).
pub(crate) fn shown_full_path() -> String {
    let Some(location) = web_sys::window().map(|w| w.location()) else {
        return String::new();
    };
    let part = |value: Result<String, wasm_bindgen::JsValue>| value.unwrap_or_default();
    format!(
        "{}{}{}",
        part(location.pathname()),
        part(location.search()),
        part(location.hash())
    )
}

/// Pushes `path` (pathname, search and hash) onto the browser history when the address bar is not showing it yet,
/// compared with [`same_address`] (the router's path is decoded, the address bar's is not); returns whether it
/// pushed. A window or history the browser refuses, which none does, pushes nothing.
pub fn push_path_if_absent(path: &str) -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    if same_address(&shown_full_path(), path) {
        return false;
    }
    window.history().is_ok_and(|h| {
        h.push_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(path))
            .is_ok()
    })
}

/// Whether `ev` is a plain primary click on a link whose target is the address the address bar already shows and
/// that is also the router's current path (`router_path`; an earlier click of the same task may have moved the router
/// on before the address bar follows). The
/// router's document-level handler skips events whose default is prevented (`leptos_router` 0.8.17
/// location/mod.rs:311), so the caller prevents the default of such a click to make it a no-op; any modifier key or
/// other button keeps its normal behaviour.
pub fn is_plain_click_on_shown_link(ev: &web_sys::MouseEvent, router_path: &str) -> bool {
    if ev.button() != 0 || ev.meta_key() || ev.alt_key() || ev.ctrl_key() || ev.shift_key() {
        return false;
    }
    let Some(anchor) = ev
        .target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .and_then(|e| e.closest("a").ok().flatten())
    else {
        return false;
    };
    anchor.get_attribute("href").is_some_and(|href| {
        same_address(&shown_full_path(), &href) && same_address(router_path, &href)
    })
}

/// Calls `on_change` whenever the layout or the colour scheme changes: the window's `resize` event and the
/// `change` event of the `prefers-color-scheme: dark` media query (ADR 0011 section 5 item 6). Dropping the value
/// stops the listening, so keep it for as long as the page lives.
pub struct LayoutWatch {
    window: web_sys::Window,
    colour: Option<web_sys::MediaQueryList>,
    on_resize: Closure<dyn FnMut(web_sys::Event)>,
    on_colour: Closure<dyn FnMut(web_sys::Event)>,
}

impl LayoutWatch {
    /// Starts listening; `None` when the browser refuses the `resize` listener.
    pub fn new(on_change: impl Fn() + 'static) -> Option<Self> {
        let window = web_sys::window()?;
        let shared = std::rc::Rc::new(on_change);
        let for_resize = shared.clone();
        let on_resize = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| for_resize());
        let on_colour = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| shared());
        window
            .add_event_listener_with_callback("resize", on_resize.as_ref().unchecked_ref())
            .ok()?;
        let colour = window
            .match_media("(prefers-color-scheme: dark)")
            .ok()
            .flatten();
        if let Some(query) = &colour {
            // A browser that refuses this one still reports every resize.
            let _ = query
                .add_event_listener_with_callback("change", on_colour.as_ref().unchecked_ref());
        }
        Some(Self {
            window,
            colour,
            on_resize,
            on_colour,
        })
    }
}

impl Drop for LayoutWatch {
    fn drop(&mut self) {
        let _ = self
            .window
            .remove_event_listener_with_callback("resize", self.on_resize.as_ref().unchecked_ref());
        if let Some(query) = &self.colour {
            let _ = query.remove_event_listener_with_callback(
                "change",
                self.on_colour.as_ref().unchecked_ref(),
            );
        }
    }
}

/// A monotonic millisecond count (`performance.now()`), for the player's windows and delays; 0 when the browser has no
/// `performance`, which no page lacks.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "performance.now() is a non-negative finite number of milliseconds, far below 2^63"
)]
pub fn monotonic_ms() -> u64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map_or(0, |p| p.now().max(0.0).floor() as u64)
}

/// Whether the page is visible (`document.visibilityState`). A page with no document counts as hidden.
pub fn page_visible() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .is_some_and(|d| d.visibility_state() == web_sys::VisibilityState::Visible)
}

/// Calls `on_change` when the page is hidden, shown or frozen: `visibilitychange` and `freeze` on the document (ADR 0008
/// section 8). Dropping the value stops the listening.
pub struct VisibilityWatch {
    document: web_sys::Document,
    on_event: Closure<dyn FnMut(web_sys::Event)>,
}

impl VisibilityWatch {
    /// Starts listening; `None` when the browser refuses the listener.
    pub fn new(on_change: impl Fn() + 'static) -> Option<Self> {
        let document = web_sys::window()?.document()?;
        let on_event = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| on_change());
        document
            .add_event_listener_with_callback("visibilitychange", on_event.as_ref().unchecked_ref())
            .ok()?;
        // A browser that has no `freeze` event still reports `visibilitychange`.
        let _ =
            document.add_event_listener_with_callback("freeze", on_event.as_ref().unchecked_ref());
        Some(Self { document, on_event })
    }
}

impl Drop for VisibilityWatch {
    fn drop(&mut self) {
        for name in ["visibilitychange", "freeze"] {
            let _ = self
                .document
                .remove_event_listener_with_callback(name, self.on_event.as_ref().unchecked_ref());
        }
    }
}

/// Calls `on_change(true)` when an element enters the viewport and `on_change(false)` when it leaves (an
/// `IntersectionObserver`). Dropping the value stops the observation.
pub struct ViewObserver {
    observer: web_sys::IntersectionObserver,
    _callback: Closure<dyn FnMut(js_sys::Array)>,
}

impl ViewObserver {
    /// Starts observing `element`; `None` when the browser refuses an `IntersectionObserver`.
    pub fn new(element: &web_sys::Element, on_change: impl Fn(bool) + 'static) -> Option<Self> {
        let callback = Closure::<dyn FnMut(js_sys::Array)>::new(move |entries: js_sys::Array| {
            // The newest entry is the last one.
            let last = entries.length().checked_sub(1).map(|i| entries.get(i));
            if let Some(Ok(entry)) =
                last.map(wasm_bindgen::JsCast::dyn_into::<web_sys::IntersectionObserverEntry>)
            {
                on_change(entry.is_intersecting());
            }
        });
        let observer =
            web_sys::IntersectionObserver::new(callback.as_ref().unchecked_ref()).ok()?;
        observer.observe(element);
        Some(Self {
            observer,
            _callback: callback,
        })
    }
}

impl Drop for ViewObserver {
    fn drop(&mut self) {
        self.observer.disconnect();
    }
}

/// Goes one step back in the session history (the same as the browser's back button).
pub fn history_back() {
    if let Some(history) = web_sys::window().and_then(|w| w.history().ok()) {
        let _ = history.back();
    }
}

/// How far the page is scrolled down, whole CSS pixels (0 with no window or a position the browser reports as not a number).
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "a float scroll offset to whole pixels: the `as` saturates and a NaN is 0, which is what is wanted"
)]
pub fn scroll_y() -> i32 {
    web_sys::window()
        .and_then(|w| w.scroll_y().ok())
        .map_or(0, |y| y.round() as i32)
}

/// Scrolls the page to `y` CSS pixels from the top (the browser clamps it to the page).
pub fn scroll_to_y(y: i32) {
    if let Some(window) = web_sys::window() {
        window.scroll_to_with_x_and_y(0.0, f64::from(y));
    }
}

/// `location.protocol` and `location.host` of the page, for a URL to the page's own origin.
pub fn page_origin() -> Option<(String, String)> {
    let location = web_sys::window()?.location();
    Some((location.protocol().ok()?, location.host().ok()?))
}

/// A WebSocket the page only listens to (the event socket, task #325): calls `on_text` with every text frame and `on_close`
/// with the close code when the socket ends (1006 when the browser saw no close frame, as on a refused upgrade). Dropping the
/// value removes the handlers and closes the socket, so keep it for as long as the page wants events, and do not drop it from
/// inside `on_close` (a closure must not be freed while it runs).
pub struct EventSocket {
    socket: web_sys::WebSocket,
    _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
    _on_close: Closure<dyn FnMut(web_sys::CloseEvent)>,
}

impl EventSocket {
    /// Opens `url` (a same-origin `ws` or `wss` address); `None` when the browser refuses it. A frame whose text is longer
    /// than `max_text` code units is dropped before it is copied into the module's memory, and a binary frame is ignored.
    pub fn open(
        url: &str,
        max_text: usize,
        on_text: impl Fn(String) + 'static,
        on_close: impl Fn(u16) + 'static,
    ) -> Option<Self> {
        let socket = web_sys::WebSocket::new(url).ok()?;
        let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
            move |event: web_sys::MessageEvent| {
                let data = event.data();
                let Some(text) = data.dyn_ref::<js_sys::JsString>() else {
                    return;
                };
                if usize::try_from(text.length()).map_or(true, |n| n > max_text) {
                    return;
                }
                on_text(String::from(text.clone()));
            },
        );
        let on_close =
            Closure::<dyn FnMut(web_sys::CloseEvent)>::new(move |event: web_sys::CloseEvent| {
                on_close(event.code());
            });
        socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        Some(Self {
            socket,
            _on_message: on_message,
            _on_close: on_close,
        })
    }
}

impl Drop for EventSocket {
    fn drop(&mut self) {
        self.socket.set_onmessage(None);
        self.socket.set_onclose(None);
        // A socket already closing or closed errors here; there is nothing left to do about it in a destructor.
        let _ = self.socket.close();
    }
}

/// How far below the window an element may be and still count as near it, CSS pixels: infinite scroll starts a page a little
/// before its end is reached.
const NEAR_MARGIN_PX: f64 = 200.0;

/// Whether `element` is in the window or within [`NEAR_MARGIN_PX`] below it, by its position now (a forced layout, so it is
/// never older than the DOM). `false` when the window is not there.
pub fn near_viewport(element: &web_sys::Element) -> bool {
    let Some(height) = web_sys::window()
        .and_then(|w| w.inner_height().ok())
        .and_then(|h| h.as_f64())
    else {
        return false;
    };
    let rect = element.get_bounding_client_rect();
    rect.bottom() >= 0.0 && rect.top() <= height + NEAR_MARGIN_PX
}

/// Copies `text` to the clipboard and says whether the browser did it. A browser has no clipboard for a page without HTTPS,
/// and may ask or refuse. Call it in the click itself: Safari refuses a later one.
pub fn copy_text(text: &str, then: impl FnOnce(bool) + 'static) {
    let clipboard = web_sys::window().map(|w| w.navigator().clipboard());
    // Typed as always there, but missing outside HTTPS.
    let Some(clipboard) =
        clipboard.filter(|c| !AsRef::<wasm_bindgen::JsValue>::as_ref(c).is_undefined())
    else {
        then(false);
        return;
    };
    let copied = clipboard.write_text(text);
    wasm_bindgen_futures::spawn_local(async move {
        then(wasm_bindgen_futures::JsFuture::from(copied).await.is_ok());
    });
}
