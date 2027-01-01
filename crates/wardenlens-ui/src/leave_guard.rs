//! Asks before a page is left whose changes are not saved (wasm only, task #833).
//!
//! | way | what happens |
//! |---|---|
//! | a link of the application, "Sign out" | the click is stopped before the router sees it, and made again after the answer |
//! | back, forward | the browser has gone already, and cannot be stopped: the address of the page is put back at once. What lay ahead in the history is gone then |
//! | reload, closing the tab, another site | the browser asks in its own words, if the user has touched the page before. Safari on an iPhone does not ask |
//! | the sign-in ends | nothing can be asked: [`KeptEdit`] |

use std::cell::Cell;
use std::rc::Rc;

use leptos::prelude::RwSignal;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;

use crate::mask_edit::Editor;
use crate::session::hooks::LOGOUT_BUTTON;
use crate::web::{history_back, push_path_if_absent, shown_full_path};

/// Changes of a page that went away without having asked, because the sign-in had ended. They wait in memory for the same user
/// and the same camera; a reload loses them.
#[derive(Clone, Copy)]
pub(crate) struct KeptEdit(pub(crate) RwSignal<Option<Kept>>);

/// Whose changes, and of which camera.
#[derive(Clone)]
pub(crate) struct Kept {
    pub(crate) user: String,
    pub(crate) camera: String,
    pub(crate) editor: Editor,
}

/// The way the user wanted to go.
#[derive(Clone)]
pub(crate) enum Wish {
    /// By a click on this link or button.
    Click(web_sys::HtmlElement),
    /// One step in the history.
    History,
}

type Listener<E> = Closure<dyn FnMut(E)>;

/// Listens for as long as it lives.
pub(crate) struct LeaveGuard {
    window: web_sys::Window,
    on_click: Listener<web_sys::MouseEvent>,
    on_popstate: Listener<web_sys::Event>,
    on_unload: Listener<web_sys::Event>,
    /// The answer was to go, so the next click or step of the history passes.
    lets_go: Rc<Cell<bool>>,
}

impl LeaveGuard {
    /// Calls `ask` instead of leaving the page at `here` while `has_unsaved`. The address bar may still show the page before it,
    /// because the router builds a page first. `None` if the browser refuses to listen.
    pub(crate) fn new(
        here: String,
        has_unsaved: impl Fn() -> bool + 'static,
        ask: impl Fn(Wish) + 'static,
    ) -> Option<Self> {
        let window = web_sys::window()?;
        let lets_go = Rc::new(Cell::new(false));
        let (has_unsaved, ask) = (Rc::new(has_unsaved), Rc::new(ask));
        let on_click = {
            let (lets_go, has_unsaved, ask) = (lets_go.clone(), has_unsaved.clone(), ask.clone());
            Closure::new(move |ev: web_sys::MouseEvent| {
                if lets_go.get() || !has_unsaved() {
                    return;
                }
                if let Some(way_out) = way_out(&ev) {
                    ev.prevent_default();
                    ev.stop_immediate_propagation();
                    ask(Wish::Click(way_out));
                }
            })
        };
        let on_popstate = {
            let (lets_go, has_unsaved) = (lets_go.clone(), has_unsaved.clone());
            Closure::new(move |ev: web_sys::Event| {
                if lets_go.take() || !has_unsaved() || path_of(&shown_full_path()) == here {
                    return;
                }
                ev.stop_immediate_propagation();
                let _ = push_path_if_absent(&here);
                ask(Wish::History);
            })
        };
        let on_unload = Closure::new(move |ev: web_sys::Event| {
            if has_unsaved() {
                ev.prevent_default();
            }
        });
        let guard = Self {
            window,
            on_click,
            on_popstate,
            on_unload,
            lets_go,
        };
        // While capturing, so before the router.
        for (name, listener) in guard.listeners() {
            guard
                .window
                .add_event_listener_with_callback_and_bool(name, listener, true)
                .ok()?;
        }
        Some(guard)
    }

    fn listeners(&self) -> [(&'static str, &js_sys::Function); 3] {
        [
            ("click", self.on_click.as_ref().unchecked_ref()),
            ("popstate", self.on_popstate.as_ref().unchecked_ref()),
            ("beforeunload", self.on_unload.as_ref().unchecked_ref()),
        ]
    }

    /// Does what the user wanted, without asking again.
    pub(crate) fn go(&self, wish: &Wish) {
        self.lets_go.set(true);
        match wish {
            Wish::Click(element) => {
                element.click();
                self.lets_go.set(false);
            }
            // The event comes later and takes the permission with it.
            Wish::History => history_back(),
        }
    }
}

impl Drop for LeaveGuard {
    fn drop(&mut self) {
        for (name, listener) in self.listeners() {
            let _ = self
                .window
                .remove_event_listener_with_callback_and_bool(name, listener, true);
        }
    }
}

fn path_of(address: &str) -> &str {
    address.split(['?', '#']).next().unwrap_or_default()
}

/// The link or button of a click by which this tab would leave the page.
fn way_out(ev: &web_sys::MouseEvent) -> Option<web_sys::HtmlElement> {
    // A new tab or window leaves nothing.
    if ev.button() != 0 || ev.meta_key() || ev.alt_key() || ev.ctrl_key() || ev.shift_key() {
        return None;
    }
    let target = ev.target()?.dyn_into::<web_sys::Element>().ok()?;
    // `#main`, "Skip to content", stays on the page.
    let ways = format!(r##"a[href]:not([target], [href^="#"]), #{LOGOUT_BUTTON}"##);
    target.closest(&ways).ok()??.dyn_into().ok()
}
