//! The areas of the motion mask over the live picture of a camera (wasm only, task #832), a part of the filter page.
//!
//! ```text
//! box (black, 16:9) > <video>, fitted into it with bars     the live player that the Live page uses
//!                   > <svg> > <g> at the place of the picture > one <path> per kind of cell
//! ```
//!
//! Which cells and which words: [`crate::mask_areas`]. Where on the picture: [`crate::mask_picture`]. This file only draws them,
//! and holds the live request while the part is on a page that is shown. What an admin edits comes from [`crate::mask_editor`].

use leptos::prelude::*;

use crate::event_filter::{Page, hooks};
use crate::layout::Viewport;
use crate::mask_areas::{Areas, Kind, View, Words, use_text};
use crate::mask_editor::{editing, surface};
use crate::mask_picture::{Picture, Place, SubStream, path, pattern_scale, place_in};
use crate::player::TileStream;
use crate::session::SessionState;
use crate::stream::Status;
use crate::tiles::{flag, tile_profile};
use crate::web::{SizeObserver, VisibilityWatch, page_visible};

/// The patterns: the size of the tile in pixels and the lines in it. They differ in shape, not only in colour. [`pattern_scale`]
/// makes them larger on a large picture.
const fn pattern(kind: Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::Learned => ("6", "M-1 1L1 -1M-1 7L7 -1M5 7L7 5"),
        Kind::Around => ("5", "M2.5 2.5h0.01"),
        Kind::Added => ("6", "M3 1V5M1 3H5"),
        Kind::Removed => ("6", "M1.75 3H4.25"),
        // Two lines cover more of the picture than one, so they are further apart.
        Kind::Locked => ("8", "M0 0L8 8M0 8L8 0"),
        Kind::NotWatched => ("6", "M-1 3H7"),
    }
}

fn fill(kind: Kind) -> String {
    format!("url(#mask-{})", kind.name())
}

/// The patterns for the areas and for the legend. Not `display: none`: a browser would then draw none of them.
#[component]
fn Patterns(place: Memo<Place>) -> impl IntoView {
    let one = move |kind: Kind| {
        let (size, lines) = pattern(kind);
        view! {
            <pattern
                id=format!("mask-{}", kind.name())
                class="mask-pattern"
                data-kind=kind.name()
                width=size
                height=size
                patternUnits="userSpaceOnUse"
                patternTransform=move || pattern_scale(place.get())
            >
                <rect width=size height=size></rect>
                // Dark under light, so that the lines are seen on every picture.
                <path class="mask-line-edge" d=lines></path>
                <path class="mask-line" d=lines></path>
            </pattern>
        }
    };
    view! {
        <svg class="mask-patterns" width="0" height="0" aria-hidden="true">
            <defs>{Kind::ALL.map(one).into_iter().collect_view()}</defs>
        </svg>
    }
}

/// The live picture for as long as this is on the page and the page is shown. `size` becomes the size of the picture.
#[component]
fn Live(
    session: RwSignal<SessionState>,
    camera: String,
    sub: RwSignal<SubStream>,
    status: RwSignal<Status>,
    size: RwSignal<[u32; 2]>,
) -> impl IntoView {
    let video_ref = NodeRef::<leptos::html::Video>::new();
    let transport = RwSignal::new("none");
    let visible = RwSignal::new(page_visible());
    let watch = StoredValue::new_local(VisibilityWatch::new(move || {
        let _ = visible.try_set(page_visible());
    }));
    let stream = StoredValue::new_local(None::<TileStream>);
    Effect::new(move |_| {
        // The main stream is right only for a camera that is known to have no other.
        let (Some(video), Some(has_sub)) = (video_ref.get(), sub.get().known()) else {
            return;
        };
        let is_visible = visible.get();
        stream.update_value(|slot| {
            let live = slot.get_or_insert_with(|| {
                let profile = tile_profile(has_sub);
                TileStream::new(
                    video,
                    camera.clone(),
                    profile,
                    has_sub,
                    session,
                    status,
                    transport,
                )
            });
            if is_visible {
                live.start();
            } else {
                live.stop();
            }
        });
    });
    on_cleanup(move || {
        // Dropping the stream aborts its request and closes its socket.
        let _ = stream.try_update_value(|stream| *stream = None);
        let _ = watch.try_update_value(|watch| *watch = None);
    });
    // Both events: the first picture, and a stream of another size later.
    let measure = move || {
        if let Some(video) = video_ref.get_untracked() {
            let now = [video.video_width(), video.video_height()];
            // A video without a source says 0; the last size is the better guess.
            if now.iter().all(|side| *side > 0) {
                size.set(now);
            }
        }
    };
    view! {
        // The part of the box that moves, for the screenshots (ADR 0011 section 5 item 7).
        <div class="mask-live" data-wl-live="">
            <video
                class="mask-video"
                node_ref=video_ref
                muted
                playsinline
                aria-hidden="true"
                on:loadedmetadata=move |_| measure()
                on:resize=move |_| measure()
            ></video>
        </div>
    }
}

/// What the page knows, for the part with the picture.
#[derive(Clone, Copy)]
pub(crate) struct Known {
    /// Which picture the filter watches.
    pub(crate) sub: RwSignal<SubStream>,
    /// What can be shown, what the filter does, and what an admin edits.
    pub(crate) page: RwSignal<Page>,
    /// Whether the user may edit.
    pub(crate) is_admin: Memo<bool>,
    /// Saves what was edited.
    pub(crate) save: Callback<()>,
    /// Becomes whether there is a picture.
    pub(crate) has_picture: RwSignal<bool>,
}

/// The part of the filter page with the picture.
pub(crate) fn mask_picture(
    session: RwSignal<SessionState>,
    camera: String,
    known: Known,
) -> impl IntoView {
    view! { <MaskPicture session camera known /> }
}

#[component]
fn MaskPicture(session: RwSignal<SessionState>, camera: String, known: Known) -> impl IntoView {
    let Known {
        sub,
        page,
        is_admin,
        save,
        has_picture,
    } = known;
    let mask = Memo::new(move |_| page.with(Page::areas));
    let read_at = Memo::new(move |_| page.with(Page::read_at));
    let is_edited = Memo::new(move |_| mask.get().is_some_and(|(_, _, is_edited)| is_edited));
    let status = RwSignal::new(Status::Stopped);
    let size = RwSignal::new([0, 0]);
    let outer = RwSignal::new(Viewport::new(0, 0));
    let place = Memo::new(move |_| place_in(outer.get(), size.get()));
    let picture = Memo::new(move |before: Option<&Picture>| {
        before
            .copied()
            .unwrap_or_default()
            .after(sub.get(), status.get())
    });
    Effect::new(move |_| has_picture.set(picture.get() == Picture::Shown));
    let is_on = RwSignal::new(true);
    let areas = Memo::new(move |_| match mask.get() {
        Some((View::Areas(areas), ..)) => Some(*areas),
        _ => None,
    });
    let has_areas = Memo::new(move |_| areas.with(Option::is_some));
    let problem = move || mask.get().map_or("", |(view, ..)| view.text());
    let used = move || match mask.get() {
        Some((_, _, true)) => "You are editing the areas. Nothing changes until you save.",
        Some((_, state, false)) => use_text(state),
        None => "",
    };
    // What is edited is always shown.
    let is_drawn = Memo::new(move |_| has_areas.get() && (is_on.get() || is_edited.get()));

    let box_ref = NodeRef::<leptos::html::Div>::new();
    let observer = StoredValue::new_local(None::<SizeObserver>);
    Effect::new(move |_| {
        if let Some(element) = box_ref.get() {
            observer.set_value(SizeObserver::new(&element, move |now| {
                let _ = outer.try_set(now);
            }));
        }
    });
    on_cleanup(move || {
        let _ = observer.try_update_value(|observer| *observer = None);
    });

    view! {
        <div class="filter-part" id=hooks::MASK>
            <h2>"Ignored areas"</h2>
            <p hidden=move || problem().is_empty()>{problem}</p>
            {move || has_areas.get().then(|| view! { <p>{used}</p> })}
            <Patterns place />
            <div
                class="mask-box"
                id=hooks::MASK_BOX
                node_ref=box_ref
                data-picture=move || picture.get().name()
            >
                <Live session camera sub status size />
                {move || {
                    is_drawn
                        .get()
                        .then(|| view! { <Grid areas place /> })
                }}
                {move || {
                    (is_edited.get() && is_admin.get())
                        .then(|| surface(page, place))
                }}
            </div>
            <p
                class="filter-hint"
                role="status"
                hidden=move || picture.get().text().is_empty()
            >
                {move || picture.get().text()}
            </p>
            {move || {
                (has_areas.get() && !is_edited.get()).then(|| view! { <Switch is_on /> })
            }}
            {move || {
                (has_areas.get() && is_admin.get()).then(|| editing(page, save))
            }}
            {move || areas.get().map(|areas| view! { <InWords areas read_at /> })}
        </div>
    }
}

/// The areas over the picture. A screen reader gets the [`InWords`] instead.
#[component]
fn Grid(areas: Memo<Option<Areas>>, place: Memo<Place>) -> impl IntoView {
    let one = move |kind: Kind| {
        let cells = move || {
            areas.with(|areas| {
                areas
                    .as_ref()
                    .map(|areas| path(&areas.cells(kind), place.get()))
            })
        };
        view! { <path data-kind=kind.name() fill=fill(kind) d=cells></path> }
    };
    view! {
        <svg class="mask-grid" id=hooks::MASK_GRID aria-hidden="true">
            <g transform=move || {
                let place = place.get();
                format!("translate({} {})", place.left, place.top)
            }>{Kind::ALL.map(one).into_iter().collect_view()}</g>
        </svg>
    }
}

#[component]
fn Switch(is_on: RwSignal<bool>) -> impl IntoView {
    view! {
        <button
            id=hooks::MASK_SWITCH
            class="filter-switch"
            type="button"
            role="switch"
            aria-checked=move || flag(is_on.get())
            on:click=move |_| is_on.update(|is_on| *is_on = !*is_on)
        >
            <span>"Show the areas on the picture"</span>
            <span class="filter-position" aria-hidden="true">
                {move || if is_on.get() { "On" } else { "Off" }}
            </span>
        </button>
    }
}

/// The legend, and the areas in words: how large and roughly where.
#[component]
fn InWords(areas: Areas, read_at: Memo<i64>) -> impl IntoView {
    let Words {
        empty,
        legend,
        summary,
    } = areas.words();
    let lines = legend.into_iter().map(|(kind, line)| {
        view! {
            <li data-kind=kind.name()>
                <svg class="mask-sample" width="32" height="32" aria-hidden="true">
                    <rect width="32" height="32" fill=fill(kind)></rect>
                </svg>
                <div>
                    <p><strong>{kind.label()}</strong> ": " {line}</p>
                    <p class="filter-hint">{kind.meaning()}</p>
                </div>
            </li>
        }
    });
    let lines: Vec<_> = lines.collect();
    let legend = if lines.is_empty() {
        view! { <p>{empty}</p> }.into_any()
    } else {
        view! { <ul class="mask-legend" aria-label="Kinds of areas">{lines}</ul> }.into_any()
    };
    let summary = (!summary.is_empty()).then(|| {
        let lines = summary.into_iter().map(|line| view! { <li>{line}</li> });
        view! {
            <ul class="mask-summary">{lines.collect_view()}</ul>
            <p class="filter-hint">{move || areas.mode_text(read_at.get())}</p>
        }
    });
    view! {
        {legend}
        {summary}
    }
}
