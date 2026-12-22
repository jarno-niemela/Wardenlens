//! The one owner of the user's preferences in the application (wasm only, task #781). The shell makes it, so it lives as long
//! as the signed-in user's shell; the Live page draws from it and the Settings page edits it. Every read and every save of the
//! preferences goes through here. The rules (what a late answer may replace) are the pure [`Shared`].

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api::client::ApiError;
use crate::api::ops::{GET_PREFERENCES, PUT_PREFERENCES};
use crate::api::types::Preferences;
use crate::preferences::Shared;
use crate::session::{SessionState, authed_client};
use crate::tiles::GridPrefs;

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

    /// The saved preferences, tracked; `None` until a read has succeeded.
    pub(crate) fn saved(self) -> Option<Preferences> {
        self.shared.with(|s| s.saved().cloned())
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
        let ticket = self.shared.with_untracked(Shared::read_started);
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

    /// Saves `values`; `done` gets the outcome, under the same rule as in [`Self::read`]. Does nothing while another save is on
    /// its way.
    pub(crate) fn save(
        self,
        values: Preferences,
        done: impl FnOnce(&Preferences, Result<(), ApiError>) + 'static,
    ) {
        if self.shared.try_update(Shared::save_started) != Some(true) {
            return;
        }
        spawn_local(async move {
            let result = authed_client(self.session)
                .call::<Preferences, _>(&PUT_PREFERENCES, &[], &[], Some(&values))
                .await;
            let (stored, outcome) = match result {
                Ok(stored) => (Some(stored), Ok(())),
                Err(error) => (None, Err(error)),
            };
            let _ = self.shared.try_update(|s| s.save_ended(stored));
            done(&values, outcome);
        });
    }
}
