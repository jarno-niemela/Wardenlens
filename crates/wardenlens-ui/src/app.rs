//! The application shell (wasm only): left rail on desktop, icon rail on tablets, bottom tab bar on phones, a top
//! bar with slots for camera health and disk fill, a theme toggle and one page per section.
//!
//! Which view shows is decided by the pure [`resolve`], and every session decision (the bootstrap, the redirect to
//! login and back, the login errors, the logout outcome) by the pure `session` module, which the native tests
//! cover; the router supplies only the current path, the query and the links (task #297).

use leptos::attr::custom::custom_attribute;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::components::{A, Router};
use leptos_router::hooks::{use_location, use_navigate, use_query_map};
use leptos_router::location::{BrowserUrl, Location, LocationProvider};

use crate::api::client::Client;
use crate::api::ops::{LOGIN, LOGOUT};
use crate::api::resilience::fetch_bootstrap;
use crate::api::types::{Bootstrap, LoginRequest, Secret};
use crate::archive_open::Return;
use crate::archive_view::{ArchiveReady, archive_page};
use crate::cameras_page::{CamerasReady, cameras_page};
use crate::filter_page::filter_page;
use crate::leave_guard::{KeptEdit, watch_steps};
use crate::live::{LiveReady, live_page};
use crate::own_password::MAYBE_CHANGED_AT_LOGIN;
use crate::own_password_page::{first_password, own_password_page};
use crate::preferences_owner::PreferencesOwner;
use crate::ready::{PageReady, SETTLE_FRAMES, SettleOwner, ready_value};
use crate::recent_page::{RecentReady, recent_page};
use crate::routes::{Route, Section, SettingsView, filter_camera, resolve};
use crate::session::{
    Environment, LoginFailure, LogoutOutcome, SIGN_IN_ENDED, SessionState, ViewKey, after_question,
    answer_limit, ask_before_login, authed_client_abortable, guard, has_edge_space, hooks,
    sign_in_ended,
};
use crate::settings_page::{SettingsReady, settings_page};
use crate::theme::Theme;
use crate::tiles::Load;
use crate::users_page::users_page;
use crate::web::{
    AbortableFetchTransport, BrowserSleeper, LayoutWatch, after_frames, apply_theme,
    is_plain_click_on_shown_link, push_path_if_absent, set_ready,
};

/// Mounts the application into the document body.
pub(crate) fn mount() {
    leptos::mount::mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    watch_steps();
    view! {
        <Router>
            <Root />
        </Router>
    }
}

/// The question of `session::ask_before_login` while it is under way.
struct Question {
    /// The token of the session that a `401` ended.
    refused: String,
    /// Keeps the login away until the answer is here, also when a second late `401` arrives meanwhile.
    asking: RwSignal<bool>,
}

/// Reads the session from the server and stores the outcome. Called at start, by the manual retry, and once after a `401`
/// (`question`) before the login shows.
fn fetch_session(state: RwSignal<SessionState>, question: Option<Question>) {
    if let Some(q) = &question {
        q.asking.set(true);
    }
    state.set(SessionState::Loading);
    spawn_local(async move {
        // A transient 503 is retried once after its Retry-After; the permanent stand-in is not (api::resilience).
        // Both are over at the limit, and the page then offers "Try again".
        let result = fetch_bootstrap(
            &AbortableFetchTransport::new(answer_limit()),
            &BrowserSleeper,
        )
        .await;
        // Signed in meanwhile: by the answer to an own password change that was under way. That session is the newer one. (A
        // second late `401` leaves the page signed out, and there the answer counts.)
        if state.try_with_untracked(|s| matches!(s, SessionState::Active(_))) == Some(true) {
            if let Some(q) = question {
                q.asking.set(false);
            }
            return;
        }
        let found = SessionState::from_bootstrap(result);
        match question {
            None => state.set(found),
            Some(q) => {
                state.set(after_question(&q.refused, found));
                q.asking.set(false);
            }
        }
    });
}

/// Set when the server has confirmed a logout: the login then shows without a question.
#[derive(Clone, Copy)]
struct SignedOut(RwSignal<bool>);

/// Set while an own password change may have been made without the page knowing (#881): the login then says so. It lives as
/// long as the page, in memory only, and a login ends it. A reload loses it, on purpose: nothing about a password is stored.
#[derive(Clone, Copy)]
pub(crate) struct PasswordDoubt(pub(crate) RwSignal<bool>);

/// The router's full path (pathname, search, hash) as `Url::to_full_path` builds it; `None` once disposed.
fn router_full_path(location: &Location) -> Option<String> {
    let mut path = location.pathname.try_get_untracked()?;
    let search = location.search.try_get_untracked()?;
    let hash = location.hash.try_get_untracked()?;
    if !search.is_empty() {
        path.push('?');
        path.push_str(search.trim_start_matches('?'));
    }
    if !hash.is_empty() && !hash.starts_with('#') {
        path.push('#');
    }
    path.push_str(&hash);
    Some(path)
}

/// Owns the session state, applies the redirect rule of `session::guard` and picks the page.
#[component]
fn Root() -> impl IntoView {
    let state = RwSignal::new(SessionState::Loading);
    fetch_session(state, None);

    let location = use_location();
    let query = use_query_map();
    let navigate = use_navigate();
    // The router holds a link navigation pending until something reports it ready, and only then does the
    // `pushState` of the address bar (and with it back, forward and reload) happen. The usual reporter is a matched
    // `Routes`, which this app does not use (the pages are chosen by `routes::resolve`, and an empty `Routes` costs
    // about 150 KB of wasm). So each change of the path reports ready here; popstate navigations have no pending
    // entry, so the call is then a no-op (#534).
    let browser_url = use_context::<BrowserUrl>();
    if browser_url.is_none() {
        leptos::logging::error!(
            "no BrowserUrl in context: link navigations will not update the address bar"
        );
    }
    // Workaround for leptos_router 0.8.17 (location/history.rs): its `path_stack` is popped on back but never pushed
    // on forward, so after back then forward the stack's top is stale, and a link click to the path that is on top
    // computes `add_to_stack == false` in `complete_navigation` and skips `pushState`: the page changes, the address
    // bar and history do not. This also happens with `<Routes>`. The router completes a navigation within the
    // microtasks that follow `ready_to_complete`, so one animation frame later the address bar either shows the new
    // path (the router pushed or replaced, and popstate arrives already showing it: nothing to do) or does not, and
    // then this pushes it once (pathname, search and hash). Remove it when a router release pushes on every non-replace,
    // non-popstate navigation whose path differs from the address bar (adversary_534_r2.rs passes without it).
    //
    // Second form of the same fault: a click on the link of the path already shown (after back then forward) takes
    // the router's `same_path` branch (location/history.rs:123-131), whose `complete_navigation` compares with the
    // stale stack top and pushes a duplicate entry (history.rs:222-236). The nav's click handler (`Shell`) prevents
    // the default of such a plain primary click before the router's window listener sees it, and that listener
    // returns early for a prevented event (location/mod.rs:311). Remove that handler under the same condition, when
    // adversary_534_r3.rs passes without it.
    let tracked = location.clone();
    Effect::new(move |_| {
        let location = tracked.clone();
        location.pathname.track();
        location.search.track();
        location.hash.track();
        let path = router_full_path(&location).unwrap_or_default();
        if let Some(url) = &browser_url {
            url.ready_to_complete();
        }
        let location = location.clone();
        after_frames(1, move || {
            // Judged against the newest path, so a navigation superseded meanwhile pushes nothing stale.
            if router_full_path(&location).as_deref() == Some(path.as_str()) {
                push_path_if_absent(&path);
            }
        });
    });
    let asking = RwSignal::new(false);
    let signed_out = RwSignal::new(false);
    provide_context(SignedOut(signed_out));
    let doubt = RwSignal::new(false);
    provide_context(PasswordDoubt(doubt));
    provide_context(KeptEdit(RwSignal::new(None)));
    // The value is the token of the session the page is signed in with.
    Effect::new(move |last: Option<Option<String>>| {
        let current = state.get();
        let path = location.pathname.get();
        let next = query.with(|q| q.get("next"));
        if asking.get() {
            return None;
        }
        let last = last.flatten();
        if let Some(refused) =
            ask_before_login(last.as_deref(), &current, signed_out.get_untracked())
        {
            fetch_session(state, Some(Question { refused, asking }));
            return None;
        }
        signed_out.set(false);
        if let Some(target) = guard(&current, &path, next.as_deref()) {
            navigate(
                &target,
                NavigateOptions {
                    replace: true,
                    ..NavigateOptions::default()
                },
            );
        }
        current.csrf_token()
    });

    // Memos, so that moving between sections does not rebuild the shell (and reset its local state). The key is the
    // identity, not the state: a new CSRF token for the same user (after `403 csrf_failed`) must not rebuild the
    // shell or the Live page, nor drop the logout error (`SessionState::view_key`).
    let current = Memo::new(move |_| state.get().view_key());
    // Held here, above the rebuilt subtree, so that even a rebuild cannot drop a pending error.
    let logout_failed = RwSignal::new(false);
    Effect::new(move |_| {
        if !matches!(current.get(), ViewKey::Active { .. }) {
            logout_failed.set(false);
        }
    });
    // Whether the login page has to say why it is there: the user did not ask for it.
    let is_leaving = RwSignal::new(false);
    provide_context(Leaving(is_leaving));
    let has_ended = RwSignal::new(false);
    Effect::new(move |was: Option<ViewKey>| {
        let now = current.get();
        // The question before the login is no step of its own, nor is one that failed and is asked again: what counts is the
        // page before it and the answer.
        if asking.get() || now.is_undecided() {
            return was.unwrap_or(now);
        }
        if was.as_ref() != Some(&now) {
            has_ended.set(sign_in_ended(
                was.as_ref(),
                &now,
                is_leaving.get_untracked(),
            ));
        }
        is_leaving.set(false);
        now
    });
    let route = Memo::new(move |_| resolve(&location.pathname.get()));
    let on_login = Memo::new(move |_| route.get() == Route::Login);
    provide_readiness(state, route);
    // What the Archive page leaves for its way back from the player (task #761); lives as long as the shell.
    provide_context(ArchiveMemory(RwSignal::new(None)));
    view! {
        <div id="app-root" data-session-state=move || state.get().name()>
            {move || match current.get() {
                ViewKey::Loading => {
                    view! { <p class="status" role="status">"Loading\u{2026}"</p> }.into_any()
                }
                ViewKey::Unavailable => {
                    view! {
                        <main class="status-page" id=hooks::SIGNIN_UNAVAILABLE>
                            <h1>"Sign-in unavailable"</h1>
                            <p>
                                "The server cannot start sessions right now. Ask the operator, "
                                "or reload this page later."
                            </p>
                        </main>
                    }
                        .into_any()
                }
                ViewKey::Failed => {
                    view! {
                        <main class="status-page" id=hooks::SESSION_FAILED>
                            <h1>"Could not read the session"</h1>
                            <p>"The server did not answer as expected."</p>
                            <button
                                id=hooks::SESSION_RETRY
                                type="button"
                                on:click=move |_| fetch_session(state, None)
                            >
                                "Try again"
                            </button>
                        </main>
                    }
                        .into_any()
                }
                ViewKey::Anonymous => {
                    if on_login.get() {
                        view! { <LoginPage state has_ended doubt /> }.into_any()
                    } else {
                        ().into_any()
                    }
                }
                ViewKey::Active { user, environment, must_change_password, .. } => {
                    if on_login.get() {
                        ().into_any()
                    } else if must_change_password {
                        first_password(state, logout_failed).into_any()
                    } else {
                        view! { <Shell state user environment logout_failed /> }.into_any()
                    }
                }
            }}
        </div>
    }
}

/// The readiness signal for the browser tests (`crate::ready`, ADR 0011 section 5 item 6): `data-wl-ready` on `<html>`
/// follows the session, the route, the Live page's first load and a settling period after every change of layout or
/// colour scheme.
fn provide_readiness(state: RwSignal<SessionState>, route: Memo<Route>) {
    let live_ready = RwSignal::new(false);
    provide_context(LiveReady(live_ready));
    let recent_ready = RwSignal::new(false);
    provide_context(RecentReady(recent_ready));
    let archive_ready = RwSignal::new(false);
    provide_context(ArchiveReady(archive_ready));
    let cameras_ready = RwSignal::new(Load::Loading);
    provide_context(CamerasReady(cameras_ready));
    let settings_ready = RwSignal::new(Load::Loading);
    provide_context(SettingsReady(settings_ready));
    // The newest change owns the settling period: an older one that ends later must not end it early.
    let changes = RwSignal::new(SettleOwner::default());
    let settling = RwSignal::new(false);
    // The watch lives as long as the shell: a stored value is dropped with its owner. When the browser refuses the
    // listener (`None`, which no browser does) nothing re-settles after a resize and the attribute stays as it
    // was: the browser tests then fail naming `data-wl-ready`, and users see no difference, so it is not logged.
    let _watch = StoredValue::new_local(LayoutWatch::new(move || {
        let Some(mine) = changes.try_update(|owner| {
            *owner = owner.next();
            *owner
        }) else {
            return;
        };
        settling.set(true);
        after_frames(SETTLE_FRAMES, move || {
            if changes
                .try_get_untracked()
                .is_some_and(|owner| owner.is_newest(mine))
            {
                let _ = settling.try_set(false);
            }
        });
    }));
    Effect::new(move |_| {
        let value = state.with(|s| {
            ready_value(
                s,
                route.get(),
                PageReady {
                    live: live_ready.get(),
                    archive: archive_ready.get(),
                    recent: recent_ready.get(),
                    cameras: cameras_ready.get(),
                    settings: settings_ready.get(),
                },
                settling.get(),
            )
        });
        set_ready(value);
    });
}

/// Shows or hides a password field. The browser may drop the selection when the type changes, so it is put
/// back; only while the field has the focus, because Safari moves the focus to a field whose selection is set.
pub(crate) fn reveal_password(
    field: &web_sys::HtmlInputElement,
    shown: RwSignal<bool>,
    show: bool,
) {
    let caret = (
        field.selection_start().ok().flatten(),
        field.selection_end().ok().flatten(),
    );
    field.set_type(if show { "text" } else { "password" });
    shown.set(show);
    let element: &web_sys::Element = field;
    let focused = document().active_element().as_ref() == Some(element);
    if let (true, (Some(start), Some(end))) = (focused, caret) {
        // A refused selection only leaves the caret where the browser put it.
        let _ = field.set_selection_range(start, end);
    }
}

/// The login form. The fields are read when the form is sent, never on `input`: a password manager can fill them in
/// without that event (#919). The password field is cleared whatever the outcome; nothing is written to browser storage.
#[component]
fn LoginPage(
    state: RwSignal<SessionState>,
    has_ended: RwSignal<bool>,
    doubt: RwSignal<bool>,
) -> impl IntoView {
    let username = NodeRef::<leptos::html::Input>::new();
    let password = NodeRef::<leptos::html::Input>::new();
    let shown = RwSignal::new(false);
    let failure = RwSignal::new(None::<LoginFailure>);
    let busy = RwSignal::new(false);
    let on_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let (Some(username), Some(field)) = (username.get_untracked(), password.get_untracked())
        else {
            return;
        };
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        failure.set(None);
        reveal_password(&field, shown, false);
        let password = field.value();
        let edge_space = has_edge_space(&password);
        let body = LoginRequest {
            username: username.value().trim().to_owned(),
            password: Secret::new(password),
        };
        spawn_local(async move {
            let result = Client::new(AbortableFetchTransport::new(answer_limit()))
                .call_detailed::<Bootstrap, _>(&LOGIN, &[], &[], Some(&body))
                .await;
            field.set_value("");
            busy.set(false);
            match result {
                Ok(boot) => {
                    doubt.set(false);
                    state.set(SessionState::from_bootstrap(Ok(boot)));
                }
                Err(error) => {
                    let why = LoginFailure::from_address_code(&error)
                        .unwrap_or_else(|| LoginFailure::from_error(&error.error));
                    failure.set(Some(why.with_edge_space(edge_space)));
                }
            }
        });
    };
    let on_reveal = move |_| {
        // Not while a login is pending: the field stays hidden from the submit to the next password.
        if busy.get_untracked() {
            return;
        }
        if let Some(field) = password.get_untracked() {
            reveal_password(&field, shown, !shown.get_untracked());
        }
    };
    view! {
        <main class="login">
            <h1>"Sign in to Wardenlens"</h1>
            {move || {
                has_ended
                    .get()
                    .then(|| {
                        view! {
                            <p id=hooks::LOGIN_ENDED role="status">
                                {SIGN_IN_ENDED}
                            </p>
                        }
                    })
            }}
            {move || {
                doubt
                    .get()
                    .then(|| {
                        view! {
                            <p id=hooks::LOGIN_NOTICE role="status">
                                {MAYBE_CHANGED_AT_LOGIN}
                            </p>
                        }
                    })
            }}
            // Without the page's own handler a form is sent as an address, passwords and all; `post` keeps them out of it.
            <form id=hooks::LOGIN_FORM method="post" on:submit=on_submit>
                <label for=hooks::LOGIN_USERNAME>"Username"</label>
                <input
                    id=hooks::LOGIN_USERNAME
                    name="username"
                    type="text"
                    autocomplete="username"
                    autocapitalize="none"
                    {..custom_attribute("autocorrect", "off")}
                    spellcheck="false"
                    required
                    node_ref=username
                />
                <label for=hooks::LOGIN_PASSWORD>"Password"</label>
                // Shown, it is a text field: without these a phone would correct the password and a browser could send it to a
                // spelling service.
                <input
                    id=hooks::LOGIN_PASSWORD
                    name="password"
                    type="password"
                    autocomplete="current-password"
                    autocapitalize="none"
                    {..custom_attribute("autocorrect", "off")}
                    spellcheck="false"
                    required
                    node_ref=password
                />
                // `mousedown` (also sent for a tap) would take the focus, and with it a phone's keyboard, from the field.
                <button
                    id=hooks::LOGIN_REVEAL
                    class="reveal"
                    type="button"
                    aria-controls=hooks::LOGIN_PASSWORD
                    aria-pressed=move || shown.get().to_string()
                    on:mousedown=|ev| ev.prevent_default()
                    on:click=on_reveal
                >
                    "Show password"
                </button>
                <button id=hooks::LOGIN_SUBMIT type="submit" prop:disabled=move || busy.get()>
                    "Sign in"
                </button>
                {move || {
                    failure
                        .get()
                        .map(|f| {
                            view! {
                                <p id=hooks::LOGIN_ERROR class="error" role="alert">
                                    {f.message()}
                                </p>
                            }
                        })
                }}
            </form>
        </main>
    }
}

/// The glyph shown for a section in the rail and the tab bar. Decorative: the label carries the meaning.
const fn icon(section: Section) -> &'static str {
    match section {
        Section::Live => "\u{25CF}",
        Section::Recent => "\u{25F7}",
        Section::Archive => "\u{25A4}",
        Section::Cameras => "\u{25C9}",
        Section::Settings => "\u{2699}",
    }
}

/// What the Archive page leaves behind when it opens the player (task #761), for the page to read when it is back: the shell
/// provides it and keeps it across the page's life. The player (`live.rs`) reads it to know it was opened from here, so that
/// closing it is a step back in the history. It is cleared when the player is closed without that step back and when a section
/// is chosen in the navigation, so a later visit to Archive starts at today.
#[derive(Clone, Copy)]
pub(crate) struct ArchiveMemory(pub(crate) RwSignal<Option<Return>>);

/// Set while the user signs out ([`sign_in_ended`]).
#[derive(Clone, Copy)]
pub(crate) struct Leaving(pub(crate) RwSignal<bool>);

#[component]
fn Shell(
    state: RwSignal<SessionState>,
    user: String,
    environment: Environment,
    logout_failed: RwSignal<bool>,
) -> impl IntoView {
    let location = use_location();
    let route = Memo::new(move |_| resolve(&location.pathname.get()));
    let settings_view = Memo::new(move |_| SettingsView::of(&location.pathname.get()));
    let filter_of = {
        let pathname = location.pathname;
        Memo::new(move |_| filter_camera(&pathname.get()).map(str::to_owned))
    };
    let memory = use_context::<ArchiveMemory>();
    // Made here, so that it outlives the pages and ends with the signed-in user (another identity rebuilds the shell).
    let preferences = PreferencesOwner::new(state);
    view! {
        <a class="skip-link" href="#main">"Skip to content"</a>
        <div class="shell">
            <TopBar state user environment logout_failed />
            // A click on the link of the section already shown, by the address bar and by the router (a click made in the same
            // task as an earlier one has not reached the address bar yet), is a no-op: see the workaround in `Root`.
            <nav
                class="nav"
                aria-label="Sections"
                on:click=move |ev| {
                    // Leaving by the navigation is not the way back from the player (task #761).
                    if let Some(memory) = memory {
                        let _ = memory.0.try_set(None);
                    }
                    if router_full_path(&location)
                        .is_some_and(|router| is_plain_click_on_shown_link(&ev, &router))
                    {
                        ev.prevent_default();
                    }
                }
            >
                {Section::ALL
                    .into_iter()
                    .map(|section| {
                        view! {
                            <A href=section.path()>
                                <span class="icon" aria-hidden="true">{icon(section)}</span>
                                <span class="label">{section.label()}</span>
                            </A>
                        }
                    })
                    .collect_view()}
            </nav>
            <main id="main" class="main" tabindex="-1">
                {move || match route.get() {
                    Route::Section(Section::Live) => live_page(state, preferences).into_any(),
                    Route::Section(Section::Recent) => recent_page(state).into_any(),
                    Route::Section(Section::Archive) => archive_page(state).into_any(),
                    Route::Section(Section::Cameras) => match filter_of.get() {
                        Some(camera) => filter_page(state, camera).into_any(),
                        None => cameras_page(state).into_any(),
                    },
                    Route::Section(Section::Settings) => {
                        match settings_view.get() {
                            SettingsView::Index => settings_page(state, preferences).into_any(),
                            SettingsView::OwnPassword => own_password_page(state).into_any(),
                            SettingsView::Users => users_page(state).into_any(),
                        }
                    }
                    Route::NotFound => view! { <NotFound /> }.into_any(),
                    // The guard leaves the login page for the return route; nothing to show meanwhile.
                    Route::Login => ().into_any(),
                }}
            </main>
        </div>
    }
}

/// Ends the session on the server and then in the page.
#[derive(Clone, Copy)]
pub(crate) struct SignOut {
    state: RwSignal<SessionState>,
    failed: RwSignal<bool>,
    confirmed: Option<SignedOut>,
    leaving: Option<Leaving>,
}

impl SignOut {
    /// `failed` is set when the server did not confirm it. Made inside the application (it reads its context).
    pub(crate) fn new(state: RwSignal<SessionState>, failed: RwSignal<bool>) -> Self {
        Self {
            state,
            failed,
            confirmed: use_context::<SignedOut>(),
            leaving: use_context::<Leaving>(),
        }
    }

    pub(crate) fn run(self) {
        let Self {
            state,
            failed: logout_failed,
            confirmed: signed_out,
            leaving,
        } = self;
        let set_leaving = move |is_leaving| {
            if let Some(Leaving(signal)) = leaving {
                let _ = signal.try_set(is_leaving);
            }
        };
        // Without a session there is nothing to end (and no CSRF token to send).
        if state.get_untracked().csrf_token().is_none() {
            return;
        }
        logout_failed.set(false);
        set_leaving(true);
        spawn_local(async move {
            // The one API entry reads the CSRF token now. On 403 csrf_failed it fetches the bootstrap once and hands it to
            // the session; the logout is not replayed (ADR 0009 section 3.2), so the failure is shown and the next click
            // uses the new token. A 401 ends the session as for any call: the page asks for a newer one before the login.
            let result = authed_client_abortable(state, answer_limit())
                .call::<(), ()>(&LOGOUT, &[], &[], None)
                .await;
            match LogoutOutcome::from_result(&result) {
                LogoutOutcome::SignedOut if result.is_ok() => {
                    if let Some(SignedOut(confirmed)) = signed_out {
                        confirmed.set(true);
                    }
                    state.set(SessionState::Anonymous);
                }
                LogoutOutcome::SignedOut => {}
                LogoutOutcome::Failed => {
                    set_leaving(false);
                    logout_failed.set(true);
                }
            }
        });
    }
}

#[component]
fn TopBar(
    state: RwSignal<SessionState>,
    user: String,
    environment: Environment,
    logout_failed: RwSignal<bool>,
) -> impl IntoView {
    let theme = RwSignal::new(Theme::default());
    let sign_out = SignOut::new(state, logout_failed);
    let user_title = user.clone();
    view! {
        <header class="topbar">
            <span class="brand">"Wardenlens"</span>
            {environment
                .badge()
                .map(|text| {
                    view! {
                        <span
                            class="env-badge"
                            id=hooks::ENV_BADGE
                            data-environment=environment.attribute()
                        >
                            {text}
                        </span>
                    }
                })}
            <span class="slot health" id="slot-health" aria-live="polite">"Cameras: \u{2014}"</span>
            <span class="slot disk" id="slot-disk" aria-live="polite">"Disk: \u{2014}"</span>
            <button
                class="theme-toggle"
                type="button"
                on:click=move |_| {
                    let next = theme.get_untracked().next();
                    theme.set(next);
                    apply_theme(next);
                }
                aria-label=move || theme.get().label()
            >
                <span class="prefix">"Theme: "</span>
                {move || theme.get().name()}
            </button>
            <span class="slot user" id=hooks::SESSION_USER title=user_title>{user}</span>
            <button class="logout" id=hooks::LOGOUT_BUTTON type="button" on:click=move |_| sign_out.run()>
                "Sign out"
            </button>
            {move || {
                logout_failed
                    .get()
                    .then(|| {
                        view! {
                            <span class="error" id=hooks::LOGOUT_ERROR role="alert">
                                "Could not sign out. Try again."
                            </span>
                        }
                    })
            }}
        </header>
    }
}

#[component]
fn NotFound() -> impl IntoView {
    view! {
        <h1>"Page not found"</h1>
        <p class="empty">"There is no such page. Use the navigation to go to a section."</p>
    }
}
