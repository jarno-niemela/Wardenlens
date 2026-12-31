//! The Settings page (wasm only, task #781): the section index, the live view preferences, and the read-only storage and
//! system sections. The sections of the change routes (#322) say that they are not available yet (#327).
//!
//! Everything that is a decision lives in the pure [`crate::settings`] and [`crate::preferences`] and is tested natively; this
//! file fetches and draws. Each section reads its own route and shows its own failure.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use serde::de::DeserializeOwned;

use crate::api::ops::{GET_STORAGE, HEALTH, Op};
use crate::api::types::{Health, StorageDto};
use crate::preferences::{Field, Form};
use crate::preferences_owner::PreferencesOwner;
use crate::routes::SettingsView;
use crate::session::{SessionState, authed_client};
use crate::settings::{
    Fact, Group, Part, bundle_fact, hooks, input_id, page_load, service_facts, state_attribute,
    storage_groups,
};
use crate::tiles::{Load, flag};
use crate::web::now_ms;

/// The Settings page's part of the readiness signal (`crate::ready`): the shell provides it and the page says whether every
/// section has its answer.
#[derive(Clone, Copy)]
pub(crate) struct SettingsReady(pub(crate) RwSignal<Load>);

/// Reads `op` into `groups` through `show`. The page may be gone when it answers, so every access after the `.await` is a
/// `try_*` form (`tests/source_scan.rs`).
fn read_groups<T: DeserializeOwned + 'static>(
    session: RwSignal<SessionState>,
    op: &'static Op,
    load: RwSignal<Load>,
    groups: RwSignal<Vec<Group>>,
    show: impl FnOnce(&T) -> Vec<Group> + 'static,
) {
    load.set(Load::Loading);
    spawn_local(async move {
        let result = authed_client(session).get::<T>(op, &[], &[]).await;
        // A `401` already ended the session (`authed_client`).
        let next = match result {
            Ok(answer) => {
                let _ = groups.try_set(show(&answer));
                Load::Ready
            }
            Err(_) => Load::Failed,
        };
        let _ = load.try_set(next);
    });
}

/// The Settings page, for the router.
pub(crate) fn settings_page(
    session: RwSignal<SessionState>,
    preferences: PreferencesOwner,
) -> impl IntoView {
    view! { <SettingsPage session preferences /> }
}

#[component]
fn SettingsPage(session: RwSignal<SessionState>, preferences: PreferencesOwner) -> impl IntoView {
    let live_view = RwSignal::new(Load::Loading);
    let storage = RwSignal::new(Load::Loading);
    let system = RwSignal::new(Load::Loading);
    let storage_facts = RwSignal::new(Vec::new());
    let system_facts = RwSignal::new(Vec::new());
    let read_preferences = move || {
        live_view.set(Load::Loading);
        preferences.read(move |ok| {
            let _ = live_view.try_set(if ok { Load::Ready } else { Load::Failed });
        });
    };
    let read_storage = move || {
        read_groups::<StorageDto>(session, &GET_STORAGE, storage, storage_facts, |answer| {
            storage_groups(answer, now_ms())
        });
    };
    let read_system = move || {
        read_groups::<Health>(session, &HEALTH, system, system_facts, |answer| {
            vec![Group {
                title: "",
                facts: service_facts(answer),
            }]
        });
    };
    read_preferences();
    read_storage();
    read_system();
    if let Some(SettingsReady(shown)) = use_context::<SettingsReady>() {
        Effect::new(move |_| {
            shown.set(page_load([live_view.get(), storage.get(), system.get()]));
        });
        on_cleanup(move || {
            // The shell may be gone first.
            let _ = shown.try_set(Load::Loading);
        });
    }
    // Another role rebuilds the page.
    let admin =
        session.with_untracked(|s| matches!(s, SessionState::Active(info) if info.is_admin()));
    let bundle = Memo::new(move |_| {
        session.with(|s| match s {
            SessionState::Active(info) => info.ui_bundle.clone(),
            _ => None,
        })
    });
    let drawn = move |groups: RwSignal<Vec<Group>>| groups.get().into_iter().map(group);
    view! {
        <section class="settings" id=hooks::PAGE>
            <h1>"Settings"</h1>
            // `rel="external"` leaves these links to the browser: it scrolls to the section and moves the keyboard's starting
            // point there, which the router's own handling does not.
            <nav class="settings-index" id=hooks::INDEX aria-label="Settings sections">
                <ul>
                    {Part::ALL
                        .into_iter()
                        .filter(|part| part.is_for(admin))
                        .map(|part| {
                            view! {
                                <li>
                                    <a href=format!("#{}", part.id()) rel="external">
                                        {part.title()}
                                    </a>
                                </li>
                            }
                        })
                        .collect_view()}
                </ul>
            </nav>
            <div class="settings-parts">
                {own_account(session)}
                {admin.then(users)}
                {read_part(
                    Part::LiveView,
                    live_view,
                    read_preferences,
                    move || view! { <PreferencesForm preferences /> }.into_any(),
                    (),
                )}
                {read_part(
                    Part::Storage,
                    storage,
                    read_storage,
                    move || drawn(storage_facts).collect_view().into_any(),
                    (),
                )}
                {read_part(
                    Part::System,
                    system,
                    read_system,
                    move || drawn(system_facts).collect_view().into_any(),
                    // Known without asking, so it shows also when the service status does not.
                    view! {
                        <dl class="settings-facts">{move || line(bundle_fact(bundle.get()))}</dl>
                    },
                )}
                {waiting_part(Part::Cameras)} {waiting_part(Part::Accounts)}
            </div>
        </section>
    }
}

/// A section that is read from the server: its notice while loading, its own failure with a retry, or `content`; then `footer`
/// in every state.
fn read_part(
    part: Part,
    load: RwSignal<Load>,
    retry: impl Fn() + Copy + Send + 'static,
    content: impl Fn() -> AnyView + Send + 'static,
    footer: impl IntoView,
) -> impl IntoView {
    view! {
        <section
            class="settings-part"
            id=part.id()
            aria-label=part.title()
            data-state=move || state_attribute(load.get())
        >
            <h2>{part.title()}</h2>
            // Always present, so that a screen reader hears it change.
            <p role="status" class="settings-notice" hidden=move || load.get() == Load::Ready>
                {move || match load.get() {
                    Load::Loading => "Loading\u{2026}",
                    Load::Failed => part.failed(),
                    Load::Ready => "",
                }}
            </p>
            {move || match load.get() {
                Load::Loading => ().into_any(),
                Load::Ready => content(),
                Load::Failed => {
                    view! {
                        <button data-hook=hooks::HOOK_RETRY type="button" on:click=move |_| retry()>
                            "Try again"
                        </button>
                    }
                        .into_any()
                }
            }}
            {footer}
        </section>
    }
}

/// Who is signed in, and the link to the page for the own password.
fn own_account(session: RwSignal<SessionState>) -> impl IntoView {
    let part = Part::OwnAccount;
    let user = session.with_untracked(|s| match s {
        SessionState::Active(info) => info.user.clone(),
        _ => String::new(),
    });
    view! {
        <section class="settings-part" id=part.id() aria-label=part.title() data-state="ready">
            <h2>{part.title()}</h2>
            <p>"You are signed in as " <strong>{user}</strong> "."</p>
            <p class="settings-links">
                <A href=SettingsView::OwnPassword.path() attr:id=hooks::OWN_PASSWORD>
                    "Change password"
                </A>
            </p>
        </section>
    }
}

/// The link to the Users page, for admins.
fn users() -> impl IntoView {
    let part = Part::Users;
    view! {
        <section class="settings-part" id=part.id() aria-label=part.title() data-state="ready">
            <h2>{part.title()}</h2>
            <p>"Add somebody, give a new password, or take access away."</p>
            <p class="settings-links">
                <A href=SettingsView::Users.path() attr:id=hooks::MANAGE_USERS>
                    "Manage users"
                </A>
            </p>
        </section>
    }
}

/// A section this version does not have.
fn waiting_part(part: Part) -> impl IntoView {
    view! {
        <section class="settings-part" id=part.id() aria-label=part.title() data-state="unavailable">
            <h2>{part.title()}</h2>
            <p class="settings-notice">{part.not_available()}</p>
        </section>
    }
}

fn group(group: Group) -> impl IntoView {
    view! {
        {(!group.title.is_empty()).then(|| view! { <h3>{group.title}</h3> })}
        <dl class="settings-facts">{group.facts.into_iter().map(line).collect_view()}</dl>
    }
}

fn line(fact: Fact) -> impl IntoView {
    view! {
        <dt>{fact.label}</dt>
        <dd>{fact.value}</dd>
    }
}

/// The preferences form. The saved values and the outcome of a save come from the application's one copy, so a save that ends
/// after the user came back to this page reaches the form too.
#[component]
fn PreferencesForm(preferences: PreferencesOwner) -> impl IntoView {
    let form = RwSignal::new(Form::default());
    preferences.follow(form);
    let on_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if let Some(values) = form.with_untracked(Form::values) {
            preferences.save(values);
        }
    };
    let status = Memo::new(move |_| form.with(|f| f.status(preferences.saving())));
    view! {
        // The page checks the values itself, so that the browser's own bubble does not hide the message.
        <form id=hooks::FORM class="settings-form" novalidate on:submit=on_submit>
            {Field::ALL.map(|field| preference(field, form)).collect_view()}
            <p class="settings-save">
                <button
                    id=hooks::SAVE
                    type="submit"
                    prop:disabled=move || form.with(|f| f.values().is_none())
                    // Not `disabled`, which would take the keyboard's focus away in the middle of a save; the status beside it
                    // says why.
                    aria-disabled=move || flag(preferences.saving())
                >
                    "Save"
                </button>
                <span
                    id=hooks::SAVE_STATUS
                    role="status"
                    data-save=move || status.get().attribute
                    class:error=move || status.get().attribute == "failed"
                >
                    {move || status.get().text}
                </span>
            </p>
        </form>
    }
}

/// One preference: its label, input, explanation and, while the text is wrong, what is wrong.
fn preference(field: Field, form: RwSignal<Form>) -> impl IntoView {
    let id = input_id(field);
    let (hint_id, error_id) = (format!("{id}-hint"), format!("{id}-error"));
    let error = Memo::new(move |_| form.with(|f| f.error(field)));
    view! {
        <div class="settings-field">
            <label for=id.clone()>{field.label()}</label>
            <input
                id=id
                name=field.name()
                type="text"
                inputmode="numeric"
                autocomplete="off"
                aria-describedby=format!("{hint_id} {error_id}")
                aria-invalid=move || flag(error.with(Option::is_some))
                prop:value=move || form.with(|f| f.text(field).to_owned())
                on:input=move |ev| form.update(|f| f.edit(field, event_target_value(&ev)))
            />
            <p class="settings-hint" id=hint_id>
                {field.hint()}
            </p>
            <p class="error" id=error_id aria-live="polite">
                {move || error.get()}
            </p>
        </div>
    }
}
