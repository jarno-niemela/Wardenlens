//! The browser calls `shared_socket` makes: Web Locks, the `BroadcastChannel`, the options objects, the page's lifecycle.

use wasm_bindgen::prelude::Closure;
use wasm_bindgen::{JsCast, JsValue};

use crate::event_share::MAX_ENVELOPE;

/// A random 32-bit number (instance ids only; nothing depends on their secrecy).
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Math.random() is in [0, 1), so the product is in [0, 2^32)"
)]
pub(super) fn random_u32() -> u32 {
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
pub(super) fn apis_available() -> bool {
    locks().is_some() && has_global("BroadcastChannel")
}

/// Sets the property `name` of an options object.
pub(super) fn set_option(options: &js_sys::Object, name: &str, value: &JsValue) {
    // A plain object accepts every property.
    let _ = js_sys::Reflect::set(options, &key(name), value);
}

/// `navigator.locks.request(name, options, callback)`; an error when the call itself throws.
pub(super) fn request_lock(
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

/// Whether the page is on screen (`document.visibilityState == "visible"`). Anything else, or a browser that does not say, is
/// "not visible": a hidden tab's timers run late, so a lock parked on a 250 ms timer (S14) would be held for a second or a minute.
pub(super) fn page_visible() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| js_sys::Reflect::get(&d, &key("visibilityState")).ok())
        .and_then(|v| v.as_string())
        .is_some_and(|state| state == "visible")
}

/// A group's `BroadcastChannel` with its message handler.
pub(super) struct Channel {
    channel: web_sys::BroadcastChannel,
    _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
}

impl Channel {
    pub(super) fn open(group: &str, on_text: impl Fn(String) + 'static) -> Option<Self> {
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

    pub(super) fn post(&self, text: &str) {
        // A closed channel throws; there is nobody left to tell.
        let _ = self.channel.post_message(&JsValue::from_str(text));
    }

    /// Stops listening and closes the channel; the handler's closure is kept until the instance goes. Idempotent: a channel
    /// that is closed already ignores both calls.
    pub(super) fn close(&self) {
        self.channel.set_onmessage(None);
        self.channel.close();
    }
}

/// The page's own end, as the leader hears of it (S13): `freeze` on the document and `pagehide` on the window. A leader that
/// stays in a frozen or cached page keeps the lock and the socket while it cannot serve anybody, so it steps down at once.
/// `pagehide` is taken whether or not the page is kept (`persisted`): a page that is not kept goes away with its socket and
/// its lock, so stepping down first costs nothing. Dropping the value removes the listeners.
pub(super) struct Lifecycle {
    document: web_sys::Document,
    window: web_sys::Window,
    on_event: Closure<dyn FnMut(web_sys::Event)>,
}

impl Lifecycle {
    /// Starts listening; `None` when the browser has no window or document or refuses a listener.
    pub(super) fn new(on_end: impl Fn() + 'static) -> Option<Self> {
        let window = web_sys::window()?;
        let document = window.document()?;
        let on_event = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| on_end());
        document
            .add_event_listener_with_callback("freeze", on_event.as_ref().unchecked_ref())
            .ok()?;
        if window
            .add_event_listener_with_callback("pagehide", on_event.as_ref().unchecked_ref())
            .is_err()
        {
            let _ = document
                .remove_event_listener_with_callback("freeze", on_event.as_ref().unchecked_ref());
            return None;
        }
        Some(Self {
            document,
            window,
            on_event,
        })
    }
}

impl Drop for Lifecycle {
    fn drop(&mut self) {
        let _ = self
            .document
            .remove_event_listener_with_callback("freeze", self.on_event.as_ref().unchecked_ref());
        let _ = self.window.remove_event_listener_with_callback(
            "pagehide",
            self.on_event.as_ref().unchecked_ref(),
        );
    }
}
