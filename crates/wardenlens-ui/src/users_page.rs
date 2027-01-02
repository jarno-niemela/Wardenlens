//! The Users page (wasm only, task #880, ADR 0020 sections 4 and 5), for admins: the list, the form for a new user and one
//! dialog for everything an action needs (the question, the password again, the generated password, a failure).
//!
//! Everything that is a decision lives in the pure [`crate::users`]; this file fetches and draws. The password of the admin
//! is only in its field. A generated password is only in the step of the flow and in the dialog, and both go when the
//! dialog is closed, when the page is left and when the browser puts the page away.

use leptos::attr::custom::custom_attribute;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;

use crate::access_view::{Removal, Whose, access_choice};
use crate::api::client::CallFailure;
use crate::api::ops::{
    ADD_USER, CHANGE_USER, DELETE_USER, GET_USER_ACCESS, LIST_USERS, RESET_PASSWORD, VERIFY_SESSION,
};
use crate::api::types::{
    AddedUser, FreshCheck, GeneratedPassword, RoleDto, Secret, UserAccess, UserDto, UserList,
    VerifyRequest,
};
use crate::app::reveal_password;
use crate::own_password::{Access, Refusal};
use crate::routes::SettingsView;
use crate::session::{SessionState, answer_limit, authed_client_abortable, session_token};
use crate::settings_page::SettingsReady;
use crate::tiles::{Load, flag};
use crate::users::{
    Action, Call, Failure, Flow, Job, LIST_AGAIN_MS, Question, Reads, Row, Step, hooks, new_name,
    password_text, role_text, rows,
};
use crate::web::{after_frames, copy_text, focus_on_page, sleep_ms};

/// What the page holds. All signals, so the struct is `Copy`.
#[derive(Clone, Copy)]
struct Page {
    session: RwSignal<SessionState>,
    rows: RwSignal<Vec<Row>>,
    load: RwSignal<Load>,
    flow: RwSignal<Flow>,
    reads: RwSignal<Reads>,
    /// The name of a new user.
    new_name: NodeRef<html::Input>,
}

impl Page {
    /// The signed-in user: name, and whether they are an admin.
    fn me(self) -> (String, bool) {
        self.session.with_untracked(|s| match s {
            SessionState::Active(info) => (info.user.clone(), info.is_admin()),
            _ => (String::new(), false),
        })
    }

    /// Whether the page has the token of a check that may still count.
    fn checked(self) -> bool {
        self.session.with_untracked(|s| s.fresh_token().is_some())
    }

    fn begin(self, action: Action) {
        let checked = self.checked();
        if let Some(job) = self.flow.try_update(|f| f.begin(action, checked)).flatten() {
            run(self, job);
        }
    }
}

/// Reads the list. While it is read again the old one stays, and only the newest read counts. The page may be gone when it
/// answers, or before a late read begins, so every access is a `try_*` form (`tests/source_scan.rs`).
fn read_users(page: Page) {
    let Some(number) = page.reads.try_update(Reads::begin) else {
        return;
    };
    if page.load.try_get_untracked() == Some(Load::Failed) {
        let _ = page.load.try_set(Load::Loading);
    }
    let (me, _) = page.me();
    spawn_local(async move {
        let result = authed_client_abortable(page.session, answer_limit())
            .get::<UserList>(&LIST_USERS, &[], &[])
            .await;
        if page.reads.try_with_untracked(|r| r.is_newest(number)) != Some(true) {
            return;
        }
        // A `401` already ended the session (`authed_client_abortable`).
        let load = match result {
            Ok(list) => {
                let _ = page.rows.try_set(rows(list.users, &me));
                Load::Ready
            }
            Err(_) => Load::Failed,
        };
        let _ = page.load.try_set(load);
    });
}

/// Sends the request of `job`, once.
fn run(page: Page, job: Job) {
    spawn_local(async move {
        let fresh = page
            .session
            .try_with_untracked(SessionState::fresh_token)
            .flatten();
        let before = session_token(page.session);
        let answer = send(page, &job.action, fresh).await;
        let added = answer.is_ok() && matches!(job.action, Action::Add { .. });
        let answer = answer.map_err(|failure| Failure::of(&job.action, &failure));
        // Nobody is there any more: a generated password is dropped here.
        let Some(after) = page.flow.try_update(|f| f.finished(job.ticket, answer)) else {
            return;
        };
        if after.forget_check {
            let _ = page
                .session
                .try_update(|s| *s = s.after_check(before.as_deref(), None));
        }
        if added && let Some(name) = page.new_name.try_get_untracked().flatten() {
            name.set_value("");
        }
        if after.reload {
            read_users(page);
        }
        if after.reload_later {
            sleep_ms(LIST_AGAIN_MS).await;
            read_users(page);
        }
    });
}

/// The request of `action`; a generated password if it makes one.
async fn send(
    page: Page,
    action: &Action,
    fresh: Option<Secret>,
) -> Result<Option<Secret>, CallFailure> {
    let client = authed_client_abortable(page.session, answer_limit());
    match action.request() {
        Call::Add(body) => client
            .change::<AddedUser, _>(&ADD_USER, &[], Some(&body), fresh)
            .await
            .map(|added| Some(added.password)),
        Call::Change(id, body) => client
            .change::<UserDto, _>(&CHANGE_USER, &[("id", &id.to_string())], Some(&body), fresh)
            .await
            .map(|_| None),
        Call::Reset(id, body) => client
            .change::<GeneratedPassword, _>(
                &RESET_PASSWORD,
                &[("id", &id.to_string())],
                Some(&body),
                fresh,
            )
            .await
            .map(|made| Some(made.password)),
        Call::Delete(id) => client
            .change::<(), ()>(&DELETE_USER, &[("id", &id.to_string())], None, fresh)
            .await
            .map(|()| None),
    }
}

/// Checks the password of the admin; if it is right and nobody cancelled meanwhile, the action goes on.
fn verify(page: Page, password: String) {
    let Some(ticket) = page.flow.try_update(Flow::check).flatten() else {
        return;
    };
    let body = VerifyRequest {
        password: Secret::new(password),
    };
    spawn_local(async move {
        let before = session_token(page.session);
        let answer = authed_client_abortable(page.session, answer_limit())
            .change::<FreshCheck, _>(&VERIFY_SESSION, &[], Some(&body), None)
            .await;
        let answer = match answer {
            Ok(check) => {
                let _ = page.session.try_update(|s| {
                    *s = s.after_check(before.as_deref(), Some(check.fresh_token));
                });
                Ok(())
            }
            Err(failure) => Err(Refusal::of(&failure)),
        };
        // `None` when the page is gone: then nothing goes on.
        if let Some(job) = page
            .flow
            .try_update(|f| f.checked(ticket, answer))
            .flatten()
        {
            run(page, job);
        }
    });
}

/// The page, for the router.
pub(crate) fn users_page(session: RwSignal<SessionState>) -> impl IntoView {
    view! {
        <section class="account users" id=hooks::PAGE>
            <p class="account-back">
                <A href=SettingsView::Index.path()>"Back to Settings"</A>
            </p>
            <h1 tabindex="-1">"Users"</h1>
            <Users session />
        </section>
    }
}

#[component]
fn Users(session: RwSignal<SessionState>) -> impl IntoView {
    let page = Page {
        session,
        rows: RwSignal::new(Vec::new()),
        load: RwSignal::new(Load::Loading),
        flow: RwSignal::new(Flow::default()),
        reads: RwSignal::new(Reads::default()),
        new_name: NodeRef::new(),
    };
    let (_, admin) = page.me();
    if admin {
        read_users(page);
    } else {
        page.load.set(Load::Ready);
    }
    if let Some(SettingsReady(shown)) = use_context::<SettingsReady>() {
        Effect::new(move |_| shown.set(page.load.get()));
        on_cleanup(move || {
            // The shell may be gone first.
            let _ = shown.try_set(Load::Loading);
        });
    }
    if !admin {
        return view! {
            <p id=hooks::NOTICE data-notice="not-admin">
                "Only an admin can see and change the users."
            </p>
        }
        .into_any();
    }
    // A page that the browser keeps for the way back must not bring a password back.
    let hidden = window_event_listener_untyped("pagehide", move |_| {
        let _ = page.flow.try_update(Flow::close);
    });
    on_cleanup(move || hidden.remove());
    let failed = Memo::new(move |_| page.load.get() == Load::Failed);
    let done = Memo::new(move |_| page.flow.with(|f| f.done.clone()));
    view! {
        // Always present, so that a screen reader hears it change.
        <p id=hooks::NOTICE role="status" hidden=move || page.load.get() == Load::Ready>
            {move || match page.load.get() {
                Load::Loading => "Loading\u{2026}",
                Load::Failed => "Could not read the users.",
                Load::Ready => "",
            }}
        </p>
        {move || {
            failed
                .get()
                .then(|| {
                    view! {
                        <button id=hooks::RETRY type="button" on:click=move |_| read_users(page)>
                            "Try again"
                        </button>
                    }
                })
        }}
        <p id=hooks::DONE class="account-done" role="status" tabindex="-1" hidden=move || done.with(Option::is_none)>
            {move || done.get()}
        </p>
        <ul class="users-list" id=hooks::LIST aria-label="Users">
            {move || page.rows.get().into_iter().map(|row| card(page, row)).collect_view()}
        </ul>
        <AddUser page />
        <Dialog page />
    }
    .into_any()
}

/// One user.
fn card(page: Page, row: Row) -> impl IntoView {
    let who = row.who.clone();
    let button = |text: &'static str, class: &'static str, action: Action| {
        view! {
            <button
                type="button"
                class=class
                aria-label=format!("{text}: {}", action.name())
                on:click=move |_| page.begin(action.clone())
            >
                {text}
            </button>
        }
    };
    let actions = if let Some(why) = row.own {
        view! {
            <p>{why}</p>
            <p class="user-actions">
                <A href=SettingsView::OwnPassword.path()>"Change your password"</A>
            </p>
        }
        .into_any()
    } else {
        let role = match row.role {
            RoleDto::Admin => RoleDto::Viewer,
            RoleDto::Viewer => RoleDto::Admin,
        };
        let role_button = match role {
            RoleDto::Admin => "Make admin",
            RoleDto::Viewer => "Make viewer",
        };
        let new_password = Action::NewPassword {
            who: who.clone(),
            disabled: row.disabled,
            remove_passkeys: false,
            revoke_keys: false,
        };
        view! {
            <p class="user-actions">
                {button("New password", "", new_password)}
                {button(role_button, "", Action::Role(who.clone(), role))}
                {if row.disabled {
                    button("Enable", "", Action::Enable(who.clone()))
                } else {
                    button("Disable", "", Action::Disable(who.clone()))
                }}
                {button("Delete", "danger", Action::Delete(who))}
            </p>
        }
        .into_any()
    };
    view! {
        <li class="user-card" data-user=row.who.name.clone() data-disabled=flag(row.disabled)>
            <h2>{row.who.name.clone()}</h2>
            <dl class="settings-facts">
                {row
                    .facts
                    .into_iter()
                    .map(|(label, value)| {
                        view! {
                            <dt>{label}</dt>
                            <dd>{value}</dd>
                        }
                    })
                    .collect_view()}
            </dl>
            {actions}
        </li>
    }
}

/// The form for a new user. Its name stays until the user is there.
#[component]
fn AddUser(page: Page) -> impl IntoView {
    let role = RwSignal::new(RoleDto::Viewer);
    let error = RwSignal::new(None::<&'static str>);
    let on_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(field) = page.new_name.get_untracked() else {
            return;
        };
        match new_name(&field.value()) {
            Ok(name) => {
                error.set(None);
                page.begin(Action::Add {
                    name,
                    role: role.get_untracked(),
                });
            }
            Err(problem) => {
                error.set(Some(problem.message()));
                let _ = field.focus();
            }
        }
    };
    let choice = move |value: RoleDto, explained: &'static str| {
        view! {
            <label class="users-role">
                <input
                    type="radio"
                    name="role"
                    value=role_text(value)
                    prop:checked=move || role.get() == value
                    on:change=move |_| role.set(value)
                />
                <span>
                    <strong>{role_text(value)}</strong>
                    " "
                    {explained}
                </span>
            </label>
        }
    };
    view! {
        <form class="password-form" id=hooks::ADD_FORM novalidate on:submit=on_submit aria-label="Add a user">
            <h2>"Add a user"</h2>
            <label for=hooks::ADD_NAME>"Name"</label>
            // Not the name of the person at the page, so no password manager fills it in.
            <input
                id=hooks::ADD_NAME
                name="new-user"
                type="text"
                autocomplete="off"
                autocapitalize="none"
                {..custom_attribute("autocorrect", "off")}
                spellcheck="false"
                aria-invalid=move || flag(error.get().is_some())
                node_ref=page.new_name
            />
            <fieldset>
                <legend>"Role"</legend>
                {choice(RoleDto::Viewer, "watches live video and recordings.")}
                {choice(RoleDto::Admin, "can also change everything, users too.")}
            </fieldset>
            <p class="settings-hint">
                "Wardenlens makes a password for the user. You see it once and pass it on."
            </p>
            <button class="primary" id=hooks::ADD_SUBMIT type="submit">
                "Add user"
            </button>
            {move || {
                error
                    .get()
                    .map(|text| {
                        view! {
                            <p id=hooks::ADD_ERROR class="error" role="alert">
                                {text}
                            </p>
                        }
                    })
            }}
        </form>
    }
}

/// The dialog of the present step. While it is open the browser keeps the rest of the page out of reach.
#[component]
fn Dialog(page: Page) -> impl IntoView {
    let flow = page.flow;
    let step = Memo::new(move |_| flow.with(|f| f.step.clone()));
    let node = NodeRef::<html::Dialog>::new();
    Effect::new(move |was_open: Option<bool>| {
        let idle = step.with(|s| *s == Step::Idle);
        let Some(dialog) = node.get() else {
            return false;
        };
        if idle && was_open != Some(true) {
            return false;
        }
        if idle {
            dialog.close();
        } else if !dialog.open() {
            let _ = dialog.show_modal();
        }
        // The step is drawn by the next frame. `data-focus` marks where the keyboard goes; after the dialog it goes to what
        // was done, or stays where the browser put it back, unless that is gone. A user who has moved it by then is left alone.
        let before = document().active_element();
        after_frames(1, move || {
            if !focus_on_page() && document().active_element() != before {
                return;
            }
            let target = if idle {
                let done = flow.try_with_untracked(|f| f.done.is_some());
                match done {
                    Some(true) => format!("#{}", hooks::DONE),
                    Some(false)
                        if document().active_element() == document().body().map(Into::into) =>
                    {
                        format!("#{} h1", hooks::PAGE)
                    }
                    _ => return,
                }
            } else {
                format!("#{} [data-focus]", hooks::DIALOG)
            };
            focus(&target);
        });
        !idle
    });
    // Escape, or the browser's own way to close a dialog.
    let on_cancel = move |ev: leptos::ev::Event| {
        ev.prevent_default();
        flow.update(Flow::cancel);
    };
    // A browser closes it at a second Escape whatever the page says: what must not be lost comes back.
    let on_close = move |_| {
        // The event comes late: a dialog that is open again belongs to the next action.
        let Some(dialog) = node.get_untracked().filter(|d| !d.open()) else {
            return;
        };
        flow.update(Flow::cancel);
        if flow.with_untracked(|f| f.step != Step::Idle) {
            let _ = dialog.show_modal();
        }
    };
    view! {
        <dialog
            class="users-dialog"
            id=hooks::DIALOG
            aria-labelledby=hooks::TITLE
            data-step=move || step.with(Step::attribute)
            node_ref=node
            on:cancel=on_cancel
            on:close=on_close
        >
            {move || match step.get() {
                Step::Idle => ().into_any(),
                Step::Asking(action) => view! { <Asking page action /> }.into_any(),
                Step::Confirming(action, error) => {
                    view! { <Confirming page purpose=action.purpose() error /> }.into_any()
                }
                Step::Checking(_) => waiting(page, "Checking your password\u{2026}", true).into_any(),
                Step::Working(_) => waiting(page, "One moment\u{2026}", false).into_any(),
                Step::Password { name, disabled, password } => {
                    view! { <Generated page name disabled password /> }.into_any()
                }
                Step::Failed(text) => failed(page, "Not done", text).into_any(),
                Step::Unknown(text) => failed(page, "No answer from the server", text).into_any(),
            }}
        </dialog>
    }
}

fn focus(selector: &str) {
    if let Ok(Some(element)) = document().query_selector(selector)
        && let Ok(element) = wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(element)
    {
        let _ = element.focus();
    }
}

/// Closes the dialog without doing anything. It has the focus when the dialog opens, so Enter alone deletes nobody.
fn cancel_button(page: Page, text: &'static str) -> impl IntoView {
    view! {
        <button
            id=hooks::CANCEL
            type="button"
            data-focus=""
            on:click=move |_| page.flow.update(Flow::cancel)
        >
            {text}
        </button>
    }
}

fn failed(page: Page, title: &'static str, text: String) -> impl IntoView {
    view! {
        <h2 id=hooks::TITLE>{title}</h2>
        <p class="error" role="alert">
            {text}
        </p>
        <p class="user-actions">{cancel_button(page, "Close")}</p>
    }
}

fn waiting(page: Page, text: &'static str, can_stop: bool) -> impl IntoView {
    view! {
        <h2 id=hooks::TITLE tabindex="-1" data-focus=(!can_stop).then_some("")>
            {text}
        </h2>
        {can_stop
            .then(|| view! { <p class="user-actions">{cancel_button(page, "Cancel")}</p> })}
    }
}

/// The question before `action`; for a new password also what else lets the user in.
#[component]
fn Asking(page: Page, action: Action) -> impl IntoView {
    let Some(Question {
        title,
        text,
        confirm,
    }) = action.question()
    else {
        return ().into_any();
    };
    let removal = Removal::none();
    let load = RwSignal::new(Load::Ready);
    let access = RwSignal::new(Access::default());
    let danger = matches!(action, Action::Delete(_));
    let whose = Whose::Of(action.name().to_owned());
    if let Action::NewPassword { who, .. } = &action {
        load.set(Load::Loading);
        let id = who.id.to_string();
        spawn_local(async move {
            let answer = authed_client_abortable(page.session, answer_limit())
                .get::<UserAccess>(&GET_USER_ACCESS, &[("id", &id)], &[])
                .await;
            let next = match answer {
                Ok(found) => {
                    let _ = access.try_set(Access::new(found.passkeys, found.keys));
                    Load::Ready
                }
                Err(_) => Load::Failed,
            };
            let _ = load.try_set(next);
        });
    }
    let on_confirm = move |_| {
        // Not before it is known what else lets the user in.
        if load.get_untracked() == Load::Loading {
            return;
        }
        let checked = page.checked();
        let job = page.flow.try_update(|f| {
            f.confirm(checked, |action| {
                if let Action::NewPassword {
                    remove_passkeys,
                    revoke_keys,
                    ..
                } = action
                {
                    *remove_passkeys = removal.passkeys.get_untracked();
                    *revoke_keys = removal.keys.get_untracked();
                }
            })
        });
        if let Some(job) = job.flatten() {
            run(page, job);
        }
    };
    view! {
        <h2 id=hooks::TITLE>{title}</h2>
        <p>{text}</p>
        {move || access.with(|a| access_choice(a, &whose, removal).into_any())}
        {move || {
            (load.get() == Load::Failed)
                .then(|| {
                    view! {
                        <p class="settings-hint" data-hook="access-failed">
                            "The passkeys and API keys of the user could not be read. They stay as they are."
                        </p>
                    }
                })
        }}
        <p class="user-actions">
            {cancel_button(page, "Cancel")}
            <button
                id=hooks::CONFIRM
                type="button"
                class=if danger { "danger" } else { "primary" }
                aria-disabled=move || flag(load.get() == Load::Loading)
                on:click=on_confirm
            >
                {confirm}
            </button>
        </p>
    }
    .into_any()
}

/// The password of the admin again; `purpose` says for what.
#[component]
fn Confirming(page: Page, purpose: String, error: Option<String>) -> impl IntoView {
    let field = NodeRef::<html::Input>::new();
    let shown = RwSignal::new(false);
    let missing = RwSignal::new(false);
    let (me, _) = page.me();
    let on_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(input) = field.get_untracked() else {
            return;
        };
        let password = input.value();
        if password.is_empty() {
            missing.set(true);
            let _ = input.focus();
            return;
        }
        // A browser may keep what a text field held.
        reveal_password(&input, shown, false);
        verify(page, password);
    };
    let on_reveal = move |_| {
        if let Some(input) = field.get_untracked() {
            reveal_password(&input, shown, !shown.get_untracked());
        }
    };
    let error = move || {
        if missing.get() {
            Some("Enter your password.".to_owned())
        } else {
            error.clone()
        }
    };
    view! {
        <h2 id=hooks::TITLE>"Enter your password"</h2>
        <p>{format!("Wardenlens asks for your own password again {purpose}.")}</p>
        <form class="password-form" method="post" novalidate on:submit=on_submit>
            <label for="users-me">"Username"</label>
            // For password managers.
            <input id="users-me" name="username" type="text" autocomplete="username" readonly value=me />
            <label for=hooks::PASSWORD>"Your password"</label>
            <input
                id=hooks::PASSWORD
                name="current-password"
                type="password"
                autocomplete="current-password"
                autocapitalize="none"
                {..custom_attribute("autocorrect", "off")}
                spellcheck="false"
                data-focus=""
                node_ref=field
            />
            // `mousedown` (also sent for a tap) would take the focus, and with it a phone's keyboard, from the field.
            <button
                id=hooks::REVEAL
                class="reveal"
                type="button"
                aria-controls=hooks::PASSWORD
                aria-pressed=move || shown.get().to_string()
                on:mousedown=|ev| ev.prevent_default()
                on:click=on_reveal
            >
                "Show password"
            </button>
            {move || {
                error()
                    .map(|text| {
                        view! {
                            <p id=hooks::PASSWORD_ERROR class="error" role="alert">
                                {text}
                            </p>
                        }
                    })
            }}
            <p class="user-actions">
                <button
                    id=hooks::CANCEL
                    type="button"
                    on:click=move |_| page.flow.update(Flow::cancel)
                >
                    "Cancel"
                </button>
                <button class="primary" id=hooks::CONFIRM type="submit">
                    "Continue"
                </button>
            </p>
        </form>
    }
}

/// The generated password, once.
#[component]
fn Generated(page: Page, name: String, disabled: bool, password: Secret) -> impl IntoView {
    let field = NodeRef::<html::Input>::new();
    let copied = RwSignal::new(None::<bool>);
    let shown = password.expose().to_owned();
    let on_copy = move |_| {
        // Asked for in the click itself, or Safari refuses it.
        copy_text(password.expose(), move |ok| {
            let _ = copied.try_set(Some(ok));
            if !ok && let Some(input) = field.try_get_untracked().flatten() {
                // Ready for the person's own copy.
                let _ = input.focus();
                input.select();
            }
        });
    };
    view! {
        <h2 id=hooks::TITLE>{format!("The password of {name}")}</h2>
        <p>
            {password_text(&name, disabled)}
        </p>
        <label for=hooks::GENERATED>"Password"</label>
        <input
            class="users-generated"
            id=hooks::GENERATED
            type="text"
            readonly
            autocomplete="off"
            spellcheck="false"
            value=shown
            node_ref=field
        />
        <p id=hooks::COPIED role="status">
            {move || match copied.get() {
                None => "",
                Some(true) => "Copied.",
                Some(false) => {
                    "Your browser did not allow the copy. The password is selected: copy it from its menu, or with Ctrl+C or Command+C."
                }
            }}
        </p>
        <p class="user-actions">
            <button id=hooks::COPY type="button" class="primary" data-focus="" on:click=on_copy>
                "Copy"
            </button>
            <button
                id=hooks::CONFIRM
                type="button"
                on:click=move |_| page.flow.update(Flow::close)
            >
                "Done"
            </button>
        </p>
    }
}
