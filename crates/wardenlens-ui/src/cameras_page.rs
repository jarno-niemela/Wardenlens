//! The Cameras page (wasm only, task #780): a read-only list of the cameras with their connection state, whether they have an
//! event source, and links to their live view, archive and false-alarm filter.
//!
//! Everything that is a decision lives in the pure [`crate::cameras`] and is tested natively; this file fetches and draws. The
//! camera list is turned into rows, which hold no host and no stream path, before anything is stored. The list is read once
//! per visit, and the page says when.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;

use crate::api::ops::LIST_CAMERAS;
use crate::api::types::CameraList;
use crate::app::ArchiveMemory;
use crate::cameras::{ADD_COMMAND, AFTER_ADD, EMPTY_WHY, Row, hooks, notice_text, rows};
use crate::event_filter::NAME as FILTER_NAME;
use crate::recent::start_text;
use crate::session::{SessionState, authed_client};
use crate::tiles::{Load, Notice};
use crate::web::now_ms;

/// The part of the readiness signal (`crate::ready`) of the Cameras page and of the pages of one camera under it: the shell
/// provides it and the page shown says how far its first data load has come.
#[derive(Clone, Copy)]
pub(crate) struct CamerasReady(pub(crate) RwSignal<Load>);

/// What the request writes. All signals, so the struct is `Copy`.
#[derive(Clone, Copy)]
struct Feed {
    session: RwSignal<SessionState>,
    rows: RwSignal<Vec<Row>>,
    load: RwSignal<Load>,
    /// When the list was read.
    read_at: RwSignal<i64>,
}

/// Reads the camera list. The page may be gone when it answers, so every access after the `.await` is a `try_*` form
/// (`tests/source_scan.rs`).
fn load_cameras(feed: Feed) {
    feed.load.set(Load::Loading);
    spawn_local(async move {
        let result = authed_client(feed.session)
            .get::<CameraList>(&LIST_CAMERAS, &[], &[])
            .await;
        // A `401` already ended the session (`authed_client`).
        let load = match result {
            Ok(list) => {
                let now = now_ms();
                let _ = feed.read_at.try_set(now);
                let _ = feed.rows.try_set(rows(list.cameras, now));
                Load::Ready
            }
            Err(_) => Load::Failed,
        };
        let _ = feed.load.try_set(load);
    });
}

/// The Cameras page, for the router.
pub(crate) fn cameras_page(session: RwSignal<SessionState>) -> impl IntoView {
    view! { <CamerasPage session /> }
}

#[component]
fn CamerasPage(session: RwSignal<SessionState>) -> impl IntoView {
    let feed = Feed {
        session,
        rows: RwSignal::new(Vec::new()),
        load: RwSignal::new(Load::Loading),
        read_at: RwSignal::new(0),
    };
    // This page is not the way back from the player: an Archive link followed from here starts at today, also when it is the
    // address the player was opened from.
    if let Some(ArchiveMemory(memory)) = use_context::<ArchiveMemory>() {
        memory.set(None);
    }
    load_cameras(feed);
    if let Some(CamerasReady(shown)) = use_context::<CamerasReady>() {
        Effect::new(move |_| shown.set(feed.load.get()));
        on_cleanup(move || {
            // The shell may be gone first.
            let _ = shown.try_set(Load::Loading);
        });
    }
    let notice = Memo::new(move |_| Notice::of(feed.load.get(), feed.rows.with(Vec::is_empty)));
    view! {
        <section class="cameras" id=hooks::PAGE>
            <h1>"Cameras"</h1>
            <p
                class="status"
                id=hooks::NOTICE
                role="status"
                hidden=move || notice.get() == Notice::None
                data-notice=move || notice.get().attribute()
            >
                {move || notice_text(notice.get())}
            </p>
            {move || match notice.get() {
                Notice::Error => {
                    view! {
                        <button id=hooks::RETRY type="button" on:click=move |_| load_cameras(feed)>
                            "Try again"
                        </button>
                    }
                        .into_any()
                }
                Notice::Empty => {
                    view! {
                        <p class="cameras-add">{EMPTY_WHY}</p>
                        <p class="cameras-add">
                            "Add one on the server with " <code id=hooks::ADD_COMMAND>{ADD_COMMAND}</code>
                            {AFTER_ADD}
                        </p>
                    }
                        .into_any()
                }
                Notice::None => {
                    view! {
                        <p class="cameras-as-of" id=hooks::AS_OF>
                            {move || {
                                format!(
                                    "As of {}. Reload the page to update.",
                                    start_text(feed.read_at.get()),
                                )
                            }}
                        </p>
                        <ul class="cameras-list" id=hooks::LIST aria-label="Cameras">
                            {move || feed.rows.get().into_iter().map(card).collect_view()}
                        </ul>
                    }
                        .into_any()
                }
                Notice::Loading => ().into_any(),
            }}
        </section>
    }
}

/// One camera.
fn card(row: Row) -> impl IntoView {
    let (no_events, event_source) = (row.no_events(), row.event_source_attribute());
    let link = |href: Option<String>, hook: &'static str, text: &'static str| {
        let label = format!("{text}: {}", row.name);
        href.map(|href| {
            view! {
                <A href=href attr:data-hook=hook attr:aria-label=label>
                    {text}
                </A>
            }
        })
    };
    let live = link(row.live.clone(), hooks::HOOK_LIVE, "Live view");
    let archive = link(row.archive.clone(), hooks::HOOK_ARCHIVE, "Archive");
    let filter = link(row.filter.clone(), hooks::HOOK_FILTER, FILTER_NAME);
    view! {
        <li
            class="camera-card"
            data-camera-id=row.id.clone()
            data-connection=row.connection
            data-event-source=event_source
        >
            <h2>{row.name.clone()}</h2>
            <dl>
                <dt>"Model"</dt>
                <dd>{row.model}</dd>
                <dt>"Streams"</dt>
                <dd>{row.streams}</dd>
                <dt>"Connection"</dt>
                <dd class="camera-connection">{row.connection_text}</dd>
                {row
                    .since
                    .map(|since| {
                        view! {
                            <dt>"Since"</dt>
                            <dd>{since}</dd>
                        }
                    })}
            </dl>
            {no_events
                .map(|text| {
                    view! {
                        <p class="camera-no-events" data-hook=hooks::HOOK_NO_EVENTS>
                            {text}
                        </p>
                    }
                })}
            <p class="camera-links">{live} {archive} {filter}</p>
        </li>
    }
}
