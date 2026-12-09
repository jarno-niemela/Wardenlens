//! The recap loop of one motion tile (wasm only, task #326): fetches the camera's recap once per event into a `Blob` (ADR 0008
//! section 10), loops it on the tile's second `<video>` at the user's recap speed, and gives it all back when the tile stops
//! wanting it.
//!
//! The decisions (which tile wants a recap, for which event, how often a refused recap is asked for again) are pure and live in
//! `motion`; this file holds the browser objects. What it bounds:
//!
//! * **One fetch at a time per page.** The tiles share a `gate` signal: a tile starts its fetch only while it is free and takes
//!   it for the length of the transfer, so the page never holds more of the server's clip slots than one (the budget leaves two
//!   for clips, recaps and downloads, ADR 0008 section 4). A tile that finds the gate taken waits: its effect tracks the gate.
//! * **No leaked object URL.** The URL of the attached `Blob` is revoked when the recap is stopped, replaced or dropped, and a
//!   fetch that outlives its tile ends itself (the generation and `alive` checks) and takes its request down with it.
//! * **No timer outlives its tile.** The wait before asking again is one `sleep_ms` that checks the generation when it wakes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;
use web_sys::{AbortController, HtmlVideoElement};

use crate::motion::{RecapStatus, recap_is_asked_again, recap_retry_delay_ms};
use crate::recorded::{ClipSource, fetch_recap};
use crate::session::SessionState;
use crate::web::sleep_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Nothing wanted, nothing held.
    Idle,
    /// A recap is wanted for the key and its fetch has not started (the gate was taken, or the tile is not in view).
    Waiting,
    /// The fetch is on its way (and holds the gate).
    Fetching,
    /// The recap is attached to the `<video>`.
    Held,
    /// The fetch failed; the next one starts after the delay.
    Cooling,
    /// Refused too often (or the browser cannot play it): no more asks for this event.
    GaveUp,
}

struct Inner {
    video: HtmlVideoElement,
    camera: String,
    csrf: Rc<dyn Fn() -> Option<String>>,
    session: RwSignal<SessionState>,
    status: RwSignal<RecapStatus>,
    /// The page's one-fetch-at-a-time gate: `true` while a tile's recap is on its way.
    gate: RwSignal<bool>,
    /// Bumped when a refused recap's wait is over, so the tile's effect asks the player again.
    nudge: RwSignal<u32>,
    alive: Cell<bool>,
    /// Bumped by every stop: work for an older one drops its result.
    generation: Cell<u32>,
    phase: Cell<Phase>,
    key: Cell<Option<u64>>,
    failures: Cell<u32>,
    /// Whether this player holds the gate.
    holds_gate: Cell<bool>,
    abort: RefCell<Option<AbortController>>,
    url: RefCell<Option<String>>,
    /// What the tile last asked for: play or hold, and the speed.
    run: Cell<bool>,
    speed: Cell<u32>,
}

impl Inner {
    fn current(&self, generation: u32) -> bool {
        self.alive.get() && self.generation.get() == generation
    }

    fn set_status(&self, status: RecapStatus) {
        let _ = self.status.try_set(status);
    }

    fn release_gate(&self) {
        if self.holds_gate.replace(false) {
            let _ = self.gate.try_set(false);
        }
    }

    /// Ends the request in flight, gives the gate back and detaches the recap from the `<video>`.
    fn stop(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        // Taken into locals: no `RefCell` borrow is held while the browser is called.
        let controller = self.abort.borrow_mut().take();
        if let Some(controller) = controller {
            controller.abort();
        }
        self.release_gate();
        self.detach();
        self.phase.set(Phase::Idle);
        self.key.set(None);
        self.set_status(RecapStatus::None);
    }

    fn detach(&self) {
        let url = self.url.borrow_mut().take();
        if let Some(url) = url {
            // Revoking a URL the browser already dropped is harmless; there is nothing to do on failure.
            let _ = web_sys::Url::revoke_object_url(&url);
            // `pause` only errors on a detached element, and the source is removed next anyway.
            let _ = self.video.pause();
            self.video.remove_attribute("src").ok();
            self.video.load();
        }
    }

    fn apply_speed(&self) {
        let rate = f64::from(self.speed.get());
        self.video.set_default_playback_rate(rate);
        self.video.set_playback_rate(rate);
    }

    /// Plays or holds the attached recap as the tile last asked.
    fn apply_run(&self) {
        self.apply_speed();
        if self.run.get() {
            // A refused or interrupted `play()` is not an error of the page.
            if let Ok(promise) = self.video.play() {
                spawn_local(async move {
                    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
                });
            }
            self.set_status(RecapStatus::Playing);
        } else {
            // `pause` cannot fail on an attached element; nothing to do if it does.
            let _ = self.video.pause();
            self.set_status(RecapStatus::Paused);
        }
    }

    fn attach(&self, blob: &web_sys::Blob) {
        let Ok(url) = web_sys::Url::create_object_url_with_blob(blob) else {
            self.phase.set(Phase::GaveUp);
            self.set_status(RecapStatus::Failed);
            return;
        };
        *self.url.borrow_mut() = Some(url.clone());
        self.video.set_src(&url);
        self.phase.set(Phase::Held);
        self.apply_run();
    }
}

/// The recap loop of one tile.
pub(crate) struct RecapPlayer {
    inner: Rc<Inner>,
    on_error: Closure<dyn FnMut()>,
}

impl RecapPlayer {
    pub(crate) fn new(
        video: HtmlVideoElement,
        camera: String,
        csrf: Rc<dyn Fn() -> Option<String>>,
        session: RwSignal<SessionState>,
        status: RwSignal<RecapStatus>,
        gate: RwSignal<bool>,
        nudge: RwSignal<u32>,
    ) -> Self {
        video.set_muted(true);
        video.set_loop(true);
        let inner = Rc::new(Inner {
            video,
            camera,
            csrf,
            session,
            status,
            gate,
            nudge,
            alive: Cell::new(true),
            generation: Cell::new(0),
            phase: Cell::new(Phase::Idle),
            key: Cell::new(None),
            failures: Cell::new(0),
            holds_gate: Cell::new(false),
            abort: RefCell::new(None),
            url: RefCell::new(None),
            run: Cell::new(false),
            speed: Cell::new(1),
        });
        // A recap the browser cannot decode is given up on: the live picture stays.
        let on_error = {
            let inner = Rc::clone(&inner);
            Closure::<dyn FnMut()>::new(move || {
                if inner.phase.get() == Phase::Held {
                    inner.generation.set(inner.generation.get().wrapping_add(1));
                    inner.detach();
                    inner.phase.set(Phase::GaveUp);
                    inner.set_status(RecapStatus::Failed);
                }
            })
        };
        // Without the listener an undecodable recap just stays attached; the tile still works.
        let _ = inner
            .video
            .add_event_listener_with_callback("error", on_error.as_ref().unchecked_ref());
        Self { inner, on_error }
    }

    /// Says what the tile wants now. `key` is the event whose recap to loop (`None`: none), `run` whether it may play (the tile
    /// is in view, the page visible, nothing over it), `speed` the playback rate and `gate_free` whether no tile holds the page's
    /// fetch gate. Called from the tile's effect, which tracks the signals it reads; calling it again with the same
    /// arguments changes nothing.
    pub(crate) fn drive(&self, key: Option<u64>, run: bool, speed: u32, gate_free: bool) {
        let inner = &self.inner;
        inner.run.set(run);
        inner.speed.set(speed);
        let Some(key) = key else {
            if inner.phase.get() != Phase::Idle {
                inner.stop();
            }
            return;
        };
        if inner.key.get() != Some(key) {
            inner.stop();
            inner.key.set(Some(key));
            inner.failures.set(0);
            inner.phase.set(Phase::Waiting);
        }
        match inner.phase.get() {
            Phase::Waiting => {
                if run && gate_free {
                    start_fetch(inner);
                } else if run {
                    inner.set_status(RecapStatus::Loading);
                } else {
                    inner.set_status(RecapStatus::None);
                }
            }
            Phase::Held => inner.apply_run(),
            Phase::Idle | Phase::Fetching | Phase::Cooling | Phase::GaveUp => {}
        }
    }
}

impl Drop for RecapPlayer {
    fn drop(&mut self) {
        let inner = &self.inner;
        inner.alive.set(false);
        // A listener that cannot be removed is on an element that is going away with this player.
        let _ = inner
            .video
            .remove_event_listener_with_callback("error", self.on_error.as_ref().unchecked_ref());
        inner.stop();
    }
}

fn start_fetch(inner: &Rc<Inner>) {
    inner.phase.set(Phase::Fetching);
    inner.set_status(RecapStatus::Loading);
    inner.holds_gate.set(true);
    let _ = inner.gate.try_set(true);
    let generation = inner.generation.get();
    let inner = Rc::clone(inner);
    spawn_local(async move {
        let result = {
            let source = ClipSource {
                camera: &inner.camera,
                csrf: &*inner.csrf,
                session: inner.session,
            };
            fetch_recap(&source, &inner.abort, &|| inner.current(generation)).await
        };
        if !inner.current(generation) {
            // Superseded: whoever stopped this one has cleaned up, and the gate is theirs to have given back.
            return;
        }
        inner.release_gate();
        match result {
            Ok((blob, _info)) => inner.attach(&blob),
            // Only an answer that asking again can change is asked again: a `404` or a `403` is final for the event.
            Err(notice) => failed(&inner, generation, recap_is_asked_again(notice)),
        }
    });
}

/// The fetch was refused or failed: keep the live picture, and, when `retry` (asking again can change the answer), ask again
/// after the delay while the schedule allows. Otherwise the event's recap is given up on at once.
fn failed(inner: &Rc<Inner>, generation: u32, retry: bool) {
    let failures = inner.failures.get().saturating_add(1);
    inner.failures.set(failures);
    inner.set_status(RecapStatus::Failed);
    let delay = if retry {
        recap_retry_delay_ms(failures)
    } else {
        None
    };
    let Some(delay) = delay else {
        inner.phase.set(Phase::GaveUp);
        return;
    };
    inner.phase.set(Phase::Cooling);
    let inner = Rc::clone(inner);
    spawn_local(async move {
        sleep_ms(i32::try_from(delay).unwrap_or(i32::MAX)).await;
        if inner.current(generation) {
            inner.phase.set(Phase::Waiting);
            // The tile's effect tracks this and drives the player again.
            let _ = inner.nudge.try_update(|n| *n = n.wrapping_add(1));
        }
    });
}
