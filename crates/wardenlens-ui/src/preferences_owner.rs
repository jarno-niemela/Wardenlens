//! The one owner of the user's preferences in the application (wasm only, task #781). The shell makes it, so it lives as long
//! as the signed-in user's shell; the Live page draws from it and the Settings page edits it. Every read and every save of the
//! preferences goes through here. The rules (what a late answer may replace) are the pure [`Shared`].

use std::cell::Cell;
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api::ops::{GET_PREFERENCES, PUT_PREFERENCES};
use crate::api::types::Preferences;
use crate::preferences::{Form, SaveFailure, Shared};
use crate::session::{SessionState, authed_client, authed_client_abortable};
use crate::tiles::GridPrefs;
use crate::web::sleep_ms;

/// How long a save may take. The server bounds its own store step to a few seconds and then answers `503`
/// (`wardenlens-api`, `STORE_STEP`), so its answer has time to cross a slow link; a person who waits for "Saving" longer than
/// this is better told that no answer came.
const SAVE_TIMEOUT_MS: i32 = 15_000;

/// The shared preferences and the session they belong to. All signals, so the struct is `Copy`.
#[derive(Clone, Copy)]
pub(crate) struct PreferencesOwner {
    session: RwSignal<SessionState>,
    shared: RwSignal<Shared>,
}

impl PreferencesOwner {
    /// Nothing is read yet.
    pub(crate) fn new(session: RwSignal<SessionState>) -> Self {
        Self {
            session,
            shared: RwSignal::new(Shared::default()),
        }
    }

    /// Keeps `form` up to date with the preferences and the latest save, for as long as the page lives.
    pub(crate) fn follow(self, form: RwSignal<Form>) {
        Effect::new(move |_| self.shared.with(|s| form.update(|f| f.follow(s))));
    }

    /// Whether a save is on its way, tracked.
    pub(crate) fn saving(self) -> bool {
        self.shared.with(Shared::saving)
    }

    /// The live grid's view of the preferences: the defaults until a read has succeeded.
    pub(crate) fn grid(self) -> Memo<GridPrefs> {
        Memo::new(move |_| {
            self.shared.with(|s| {
                s.saved()
                    .map_or_else(GridPrefs::default, GridPrefs::from_preferences)
            })
        })
    }

    /// Reads the preferences; `done` gets whether that worked. The page or the shell may be gone by then, so what `done` writes
    /// must be a `try_*` form.
    pub(crate) fn read(self, done: impl FnOnce(bool) + 'static) {
        // A save that ended after the shell went away reads too: then there is nothing to read for.
        let Some(ticket) = self.shared.try_update_untracked(Shared::read_started) else {
            return;
        };
        spawn_local(async move {
            let result = authed_client(self.session)
                .get::<Preferences>(&GET_PREFERENCES, &[], &[])
                .await;
            // A `401` already ended the session (`authed_client`).
            let ok = result.is_ok();
            if let Ok(answer) = result {
                let _ = self.shared.try_update(|s| s.read_answered(ticket, answer));
            }
            done(ok);
        });
    }

    /// Saves `values`; the outcome is in the shared state, for whichever form follows it then. Does nothing while another save is
    /// on its way.
    ///
    /// A save that has no answer after [`SAVE_TIMEOUT_MS`] is aborted and counts as [`SaveFailure::Unconfirmed`].
    pub(crate) fn save(self, values: Preferences) {
        if self.shared.try_update(Shared::save_started) != Some(true) {
            return;
        }
        let controller = web_sys::AbortController::new().ok();
        let client = authed_client_abortable(
            self.session,
            controller.as_ref().map(web_sys::AbortController::signal),
        );
        // The answer and the timer both end the save; the first one counts.
        let open = Rc::new(Cell::new(true));
        {
            let (open, values) = (Rc::clone(&open), values.clone());
            spawn_local(async move {
                let result = client
                    .call::<Preferences, _>(&PUT_PREFERENCES, &[], &[], Some(&values))
                    .await
                    .map_err(|error| SaveFailure::from_error(&error));
                if open.replace(false) {
                    self.end_save(values, result);
                }
            });
        }
        spawn_local(async move {
            sleep_ms(SAVE_TIMEOUT_MS).await;
            if open.replace(false) {
                if let Some(controller) = &controller {
                    controller.abort();
                }
                self.end_save(values, Err(SaveFailure::Unconfirmed));
            }
        });
    }

    /// The save of `sent` ended. When the server may have stored it all the same, the preferences are read again.
    fn end_save(self, sent: Preferences, result: Result<Preferences, SaveFailure>) {
        let unconfirmed = result == Err(SaveFailure::Unconfirmed);
        let _ = self.shared.try_update(|s| match result {
            Ok(stored) => s.save_ended(Some(stored)),
            Err(failure) => s.save_failed(sent, failure),
        });
        if unconfirmed {
            // A failed read leaves the failure as it is: still unconfirmed.
            self.read(|_| ());
        }
    }
}
