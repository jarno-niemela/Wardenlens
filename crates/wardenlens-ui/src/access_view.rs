//! What besides a password lets a user in (wasm only, tasks #881 and #880, ADR 0020 section 4): the passkeys and API keys with
//! their dates, and the choice to remove them with the old password. Nothing is removed unless the person asks for it, and
//! nothing is shown while there is nothing.

use leptos::prelude::*;

use crate::own_password::{Access, AccessLine};

/// Whose passkeys and keys they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Whose {
    /// The person at the page.
    Own,
    /// Another user, by name.
    #[expect(dead_code, reason = "the Users page (#880) comes with the next commit")]
    Of(String),
}

/// What is to be removed. It starts with nothing.
#[derive(Clone, Copy)]
pub(crate) struct Removal {
    pub(crate) passkeys: RwSignal<bool>,
    pub(crate) keys: RwSignal<bool>,
}

impl Removal {
    pub(crate) fn none() -> Self {
        Self {
            passkeys: RwSignal::new(false),
            keys: RwSignal::new(false),
        }
    }
}

/// The lists and the choice, or nothing.
pub(crate) fn access_choice(access: &Access, whose: &Whose, removal: Removal) -> impl IntoView {
    if access.is_empty() {
        return ().into_any();
    }
    let intro = match whose {
        Whose::Own => {
            "You can also get in with the following, without the password. They stay unless you choose to remove them. \
             Remove what you do not know."
                .to_owned()
        }
        Whose::Of(name) => format!(
            "{name} can also get in with the following, without the password. They stay unless you choose to remove them."
        ),
    };
    let part = |title: &'static str,
                remove: &'static str,
                hook: &'static str,
                lines: &[AccessLine],
                chosen: RwSignal<bool>| {
        (!lines.is_empty()).then(|| {
            let lines = lines.to_vec();
            view! {
                <h2>{title}</h2>
                <ul class="access-list">
                    {lines
                        .into_iter()
                        .map(|line| {
                            view! {
                                <li>
                                    <strong>{line.name}</strong>
                                    <span>{line.dates}</span>
                                </li>
                            }
                        })
                        .collect_view()}
                </ul>
                <label class="access-remove">
                    <input
                        type="checkbox"
                        data-hook=hook
                        prop:checked=move || chosen.get()
                        on:change=move |ev| chosen.set(event_target_checked(&ev))
                    />
                    <span>{remove}</span>
                </label>
            }
        })
    };
    view! {
        <div class="access" data-hook="access">
            <p>{intro}</p>
            {part(
                "Passkeys",
                "Remove these passkeys",
                "remove-passkeys",
                &access.passkeys,
                removal.passkeys,
            )}
            {part("API keys", "Remove these API keys", "remove-keys", &access.keys, removal.keys)}
        </div>
    }
    .into_any()
}
