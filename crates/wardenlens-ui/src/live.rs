//! The Live page (wasm only, task #303): the adaptive grid of camera tiles.
//!
//! Everything that is a decision lives in the pure `layout` and `tiles` modules and is tested natively; this file
//! fetches the cameras (and the user's grid preferences), measures the grid area with a `ResizeObserver` and renders
//! what the pure functions return. Video in tiles is task #305.

use std::time::Duration;

use leptos::leptos_dom::helpers::{IntervalHandle, set_interval_with_handle};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api::client::Client;
use crate::api::ops::{GET_PREFERENCES, LIST_CAMERAS};
use crate::api::types::{CameraDto, CameraList, Preferences};
use crate::layout::{Layout, Viewport, layout, more_count};
use crate::tiles::{GridPrefs, TileState, hooks, offline_duration, order, tile_state};
use crate::web::{SizeObserver, now_ms, set_css_property};

/// How often the camera list is read again, seconds. The tile states come from this until the push of task #300.
const REFRESH_SECONDS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Load {
    Loading,
    Ready,
    Failed,
}

fn fetch_cameras(cameras: RwSignal<Vec<CameraDto>>, load: RwSignal<Load>, now: RwSignal<i64>) {
    spawn_local(async move {
        let result = Client::new(crate::web::FetchTransport)
            .get::<CameraList>(&LIST_CAMERAS, &[], &[])
            .await;
        now.set(now_ms());
        match result {
            Ok(list) => {
                cameras.set(list.cameras);
                load.set(Load::Ready);
            }
            // A refresh that fails keeps the last list on screen; only the first read can fail the page.
            Err(_) => {
                if load.get_untracked() != Load::Ready {
                    load.set(Load::Failed);
                }
            }
        }
    });
}

fn fetch_preferences(prefs: RwSignal<GridPrefs>) {
    spawn_local(async move {
        let result = Client::new(crate::web::FetchTransport)
            .get::<Preferences>(&GET_PREFERENCES, &[], &[])
            .await;
        // The defaults stay when the preferences cannot be read.
        if let Ok(p) = result {
            prefs.set(GridPrefs::from_preferences(&p));
        }
    });
}

/// Tile size and column count reach the stylesheet through the CSSOM, never a `style` attribute.
fn publish_layout(grid_ref: NodeRef<leptos::html::Div>, layout_now: Memo<Layout>) {
    Effect::new(move |_| {
        let (Some(grid), l) = (grid_ref.get(), layout_now.get()) else {
            return;
        };
        let element: &web_sys::Element = grid.as_ref();
        set_css_property(element, "--live-columns", &l.columns.max(1).to_string());
        set_css_property(element, "--live-tile-width", &format!("{}px", l.tile_width));
        set_css_property(
            element,
            "--live-tile-height",
            &format!("{}px", l.tile_height),
        );
    });
}

/// The notice above the grid: loading, the failed read with its retry, or the empty registry.
fn notice(load: RwSignal<Load>, cameras: RwSignal<Vec<CameraDto>>, now: RwSignal<i64>) -> AnyView {
    match load.get() {
        Load::Loading => {
            view! { <p class="status" role="status" id=hooks::LOADING>"Loading cameras\u{2026}"</p> }
                .into_any()
        }
        Load::Failed => {
            view! {
                <div class="status" id=hooks::ERROR role="alert">
                    <p class="error">"Could not read the cameras."</p>
                    <button
                        id=hooks::RETRY
                        type="button"
                        on:click=move |_| {
                            load.set(Load::Loading);
                            fetch_cameras(cameras, load, now);
                        }
                    >
                        "Try again"
                    </button>
                </div>
            }
                .into_any()
        }
        Load::Ready if cameras.with(Vec::is_empty) => {
            view! { <p class="empty" id=hooks::EMPTY>"No cameras are set up."</p> }.into_any()
        }
        Load::Ready => ().into_any(),
    }
}

/// The Live page, for the router.
pub(crate) fn live_page() -> impl IntoView {
    view! { <LivePage /> }
}

#[component]
fn LivePage() -> impl IntoView {
    let cameras = RwSignal::new(Vec::<CameraDto>::new());
    let load = RwSignal::new(Load::Loading);
    let prefs = RwSignal::new(GridPrefs::default());
    let size = RwSignal::new(None::<Viewport>);
    let now = RwSignal::new(now_ms());
    let grid_ref = NodeRef::<leptos::html::Div>::new();

    fetch_cameras(cameras, load, now);
    fetch_preferences(prefs);
    let timer = StoredValue::new_local(
        set_interval_with_handle(
            move || fetch_cameras(cameras, load, now),
            Duration::from_secs(REFRESH_SECONDS),
        )
        .ok(),
    );
    let observer = StoredValue::new_local(None::<SizeObserver>);
    on_cleanup(move || {
        if let Some(Some(handle)) = timer.try_with_value(|h: &Option<IntervalHandle>| *h) {
            handle.clear();
        }
        // Dropping the observer disconnects it.
        let _ = observer.try_update_value(|o| *o = None);
    });
    Effect::new(move |_| {
        if let Some(grid) = grid_ref.get() {
            let element: &web_sys::Element = grid.as_ref();
            observer.set_value(SizeObserver::new(element, move |v| size.set(Some(v))));
        }
    });

    let ordered = Memo::new(move |_| cameras.with(|c| order(c, &[], &[], &[])));
    let layout_now = Memo::new(move |_| {
        let p = prefs.get();
        let total = cameras.with(Vec::len);
        size.get()
            .map_or(Layout::EMPTY, |v| layout(v, p.min_tile, p.max_tiles, total))
    });
    publish_layout(grid_ref, layout_now);
    let visible_ids = Memo::new(move |_| {
        let shown = usize::try_from(layout_now.get().visible).unwrap_or(0);
        cameras.with(|c| {
            ordered
                .get()
                .into_iter()
                .take(shown)
                .filter_map(|i| c.get(i).map(|camera| camera.id.clone()))
                .collect::<Vec<String>>()
        })
    });
    let more = Memo::new(move |_| more_count(cameras.with(Vec::len), layout_now.get().visible));

    view! {
        <section class="live" id=hooks::PAGE>
            <h1 class="sr-only">"Live"</h1>
            {move || notice(load, cameras, now)}
            <div
                class="live-grid"
                id=hooks::GRID
                node_ref=grid_ref
                data-columns=move || layout_now.get().columns
                data-rows=move || layout_now.get().rows
                data-visible=move || layout_now.get().visible
                data-total=move || cameras.with(Vec::len)
                data-tile-width=move || layout_now.get().tile_width
                data-tile-height=move || layout_now.get().tile_height
                data-below-minimum=move || layout_now.get().below_minimum
            >
                <For
                    each=move || visible_ids.get()
                    key=|id| id.clone()
                    children=move |id| view! { <Tile id cameras now /> }
                />
            </div>
            <p class="live-more" id=hooks::MORE data-more-count=move || more.get() aria-live="polite">
                {move || {
                    let n = more.get();
                    (n > 0).then(|| format!("+{n} more"))
                }}
            </p>
        </section>
    }
}

#[component]
fn Tile(id: String, cameras: RwSignal<Vec<CameraDto>>, now: RwSignal<i64>) -> impl IntoView {
    let camera = {
        let id = id.clone();
        Memo::new(move |_| cameras.with(|c| c.iter().find(|x| x.id == id).cloned()))
    };
    let state = Memo::new(move |_| {
        camera.with(|c| tile_state(c.as_ref().and_then(|c| c.connection.as_ref())))
    });
    view! {
        <article
            class=hooks::TILE_CLASS
            data-camera-id=id
            data-tile-state=move || state.get().attribute()
            data-offline-reason=move || match state.get() {
                TileState::Offline { reason, .. } => Some(reason.attribute()),
                TileState::Idle => None,
            }
            data-offline-since=move || match state.get() {
                TileState::Offline { since_ms, .. } => Some(since_ms),
                TileState::Idle => None,
            }
        >
            <h2 class="tile-name" data-hook=hooks::HOOK_NAME>
                {move || camera.with(|c| c.as_ref().map(|c| c.display_name.clone()))}
            </h2>
            {move || match state.get() {
                TileState::Idle => ().into_any(),
                TileState::Offline { reason, since_ms } => {
                    view! {
                        <p class="tile-offline">
                            <span data-hook=hooks::HOOK_REASON>{reason.text()}</span>
                            " \u{b7} "
                            <span data-hook=hooks::HOOK_SINCE>
                                {move || format!("for {}", offline_duration(since_ms, now.get()))}
                            </span>
                        </p>
                    }
                        .into_any()
                }
            }}
        </article>
    }
}
