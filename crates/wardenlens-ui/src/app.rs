//! The application shell (wasm only): left rail on desktop, icon rail on tablets, bottom tab bar on phones, a top
//! bar with slots for camera health and disk fill, a theme toggle and one empty page per section.
//!
//! Which view shows is decided by the pure [`resolve`], which the native tests cover; the router supplies only the
//! current path and the links.

use leptos::prelude::*;
use leptos_router::components::{A, Router};
use leptos_router::hooks::use_location;

use crate::routes::{Route, Section, resolve};
use crate::theme::Theme;
use crate::web::apply_theme;

/// Mounts the application into the document body.
pub(crate) fn mount() {
    leptos::mount::mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    view! {
        <Router>
            <Shell />
        </Router>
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

#[component]
fn Shell() -> impl IntoView {
    let location = use_location();
    let route = Memo::new(move |_| resolve(&location.pathname.get()));
    view! {
        <a class="skip-link" href="#main">"Skip to content"</a>
        <div class="shell">
            <TopBar />
            <nav class="nav" aria-label="Sections">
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
                    Route::Section(section) => view! { <EmptyPage section /> }.into_any(),
                    Route::NotFound => view! { <NotFound /> }.into_any(),
                }}
            </main>
        </div>
    }
}

#[component]
fn TopBar() -> impl IntoView {
    let theme = RwSignal::new(Theme::default());
    view! {
        <header class="topbar">
            <span class="brand">"Wardenlens"</span>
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
            >
                {move || theme.get().label()}
            </button>
        </header>
    }
}

#[component]
fn EmptyPage(section: Section) -> impl IntoView {
    view! {
        <h1>{section.label()}</h1>
        <p class="empty">"Nothing to show yet."</p>
    }
}

#[component]
fn NotFound() -> impl IntoView {
    view! {
        <h1>"Page not found"</h1>
        <p class="empty">"There is no such page. Use the navigation to go to a section."</p>
    }
}
