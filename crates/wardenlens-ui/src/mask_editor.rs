//! The controls with which an admin edits the areas of the motion mask (wasm only, task #833): the squares over the picture, the
//! buttons under it, and the question before changes are lost. Every decision is in the pure [`crate::mask_edit`].

use leptos::ev;
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::event_filter::{Page, hooks};
use crate::leave_guard::{LeaveGuard, Steps, Wish};
use crate::mask_areas::CellSet;
use crate::mask_edit::{Editor, TOOLS, Tool, tool};
use crate::mask_picture::{Place, cell_at, path};
use crate::tiles::flag;
use crate::web::{after_frames, focus_in_place, focus_on_page};

/// Rows of one press of Page Up or Page Down.
const PAGE_ROWS: i32 = 6;

/// Runs `change`, which can take the thing with the keyboard's focus off the page. Then the focus goes on at what has taken its
/// place, without scrolling. A user who is elsewhere, also with a click on plain text, stays there.
pub(crate) fn keep_focus<R>(change: impl FnOnce() -> R) -> R {
    let is_in = |id: &str| {
        document()
            .active_element()
            .is_some_and(|focused| focused.closest(&format!("#{id}")).ok().flatten().is_some())
    };
    let was_in = [hooks::RETRY, hooks::EDITOR, hooks::SURFACE, hooks::EDIT].map(is_in);
    let changed = change();
    let [was_at_retry, was_editing @ ..] = was_in;
    if was_at_retry || was_editing.contains(&true) {
        after_frames(1, move || {
            if !focus_on_page() {
                return;
            }
            let next: &[&str] = if was_at_retry {
                &[]
            } else {
                &[hooks::SURFACE, hooks::EDIT]
            };
            let heading = format!("#{} h1", hooks::PAGE);
            let places = next.iter().map(|id| format!("#{id}")).chain([heading]);
            let mut found = places.filter_map(|place| document().query_selector(&place).ok()?);
            if let Some(element) = found.next().and_then(|e| e.dyn_into().ok()) {
                focus_in_place(&element);
            }
        });
    }
    changed
}

fn change(page: RwSignal<Page>, change: impl FnOnce(&mut Editor)) {
    page.update(|page| page.change_areas(change));
}

/// The pointer's place in the box, in whole pixels.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "a position on the screen, far below 2^31; `as` saturates"
)]
fn place_in_box(ev: &web_sys::PointerEvent) -> Option<[i32; 2]> {
    let surface = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
    let edge = surface.get_bounding_client_rect();
    Some([
        (f64::from(ev.client_x()) - edge.left()).floor() as i32,
        (f64::from(ev.client_y()) - edge.top()).floor() as i32,
    ])
}

/// A key was pressed on the squares.
fn key(page: RwSignal<Page>, ev: &web_sys::KeyboardEvent) {
    if ev.ctrl_key() || ev.alt_key() || ev.meta_key() {
        return;
    }
    let steps = match ev.key().as_str() {
        "ArrowLeft" => [-1, 0],
        "ArrowRight" => [1, 0],
        "ArrowUp" => [0, -1],
        "ArrowDown" => [0, 1],
        "Home" => [i32::MIN, 0],
        "End" => [i32::MAX, 0],
        "PageUp" => [0, -PAGE_ROWS],
        "PageDown" => [0, PAGE_ROWS],
        " " | "Enter" => {
            ev.prevent_default();
            change(page, Editor::toggle);
            return;
        }
        "Escape" => {
            change(page, Editor::clear_selection);
            return;
        }
        _ => return,
    };
    ev.prevent_default();
    change(page, |editor| editor.step(steps, ev.shift_key()));
}

/// Whether the left button, or the finger, is down.
fn is_pressed(ev: &web_sys::PointerEvent) -> bool {
    ev.buttons() & 1 != 0
}

/// The squares over the picture while they are edited: takes the pointer and the keys, and shows the selection and the frame.
pub(crate) fn surface(page: RwSignal<Page>, place: Memo<Place>) -> impl IntoView {
    view! { <Surface page place /> }
}

#[component]
fn Surface(page: RwSignal<Page>, place: Memo<Place>) -> impl IntoView {
    let cell = move |ev: &web_sys::PointerEvent, is_dragging| {
        cell_at(place.get_untracked(), place_in_box(ev)?, is_dragging)
    };
    let on_down = move |ev: web_sys::PointerEvent| {
        if !ev.is_primary() || ev.button() != 0 {
            return;
        }
        let Some(cell) = cell(&ev, false) else {
            return;
        };
        // So that the way goes on outside the box. A browser that refuses ends it at the edge.
        if let Some(surface) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            let _ = surface.set_pointer_capture(ev.pointer_id());
        }
        let is_coarse = ev.pointer_type() == "touch";
        change(page, |editor| editor.press(cell, is_coarse));
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        if !ev.is_primary() {
            return;
        }
        if !is_pressed(&ev) {
            // It was let go where nobody told this page.
            page.maybe_update(|page| {
                let is_dragging = page.editor().is_some_and(Editor::is_dragging);
                page.change_areas(Editor::release);
                is_dragging
            });
            return;
        }
        let Some(cell) = cell(&ev, true) else {
            return;
        };
        page.maybe_update(|page| {
            let mut has_changed = false;
            page.change_areas(|editor| has_changed = editor.drag_to(cell));
            has_changed
        });
    };
    // Another finger ends nothing.
    let end = move |ev: &web_sys::PointerEvent, how: fn(&mut Editor)| {
        if ev.is_primary() {
            change(page, how);
        }
    };
    let drawn = move |of: fn(&Editor) -> CellSet| {
        move || {
            let cells = page.with(|page| page.editor().map(of));
            cells.map(|cells| path(&cells, place.get()))
        }
    };
    let frame = drawn(|editor| CellSet::rectangle(editor.cursor(), editor.cursor()));
    view! {
        <div
            class="mask-surface"
            id=hooks::SURFACE
            tabindex="0"
            role="application"
            aria-label="Squares of the picture"
            aria-describedby=format!("filter-editor-help {}", hooks::PLACE)
            on:pointerdown=on_down
            on:pointermove=on_move
            on:pointerup=move |ev| end(&ev, Editor::release)
            on:pointercancel=move |ev| end(&ev, Editor::cancel_drag)
            on:contextmenu=|ev| ev.prevent_default()
            on:keydown=move |ev| key(page, &ev)
        >
            <svg class="mask-grid" aria-hidden="true">
                <g transform=move || {
                    let place = place.get();
                    format!("translate({} {})", place.left, place.top)
                }>
                    <path class="mask-selected-edge" d=drawn(|editor| *editor.selection())></path>
                    <path class="mask-selected" d=drawn(|editor| *editor.selection())></path>
                    <path class="mask-frame-edge" d=frame></path>
                    <path class="mask-frame" d=frame></path>
                </g>
            </svg>
        </div>
    }
}

/// The button that begins the editing, or its controls.
pub(crate) fn editing(page: RwSignal<Page>, save: Callback<()>) -> impl IntoView {
    view! { <Editing page save /> }
}

#[component]
fn Editing(page: RwSignal<Page>, save: Callback<()>) -> impl IntoView {
    let is_open = Memo::new(move |_| page.with(|page| page.editor().is_some()));
    let has_saved = move || page.with(Page::has_saved_areas);
    let begin = move |_| {
        keep_focus(|| page.update(|page| page.edit_areas(CellSet::default())));
    };
    view! {
        {move || {
            if is_open.get() {
                view! { <Controls page save /> }.into_any()
            } else {
                view! {
                    <button
                        id=hooks::EDIT
                        type="button"
                        aria-disabled=move || flag(!page.with(Page::can_edit_areas))
                        on:click=begin
                    >
                        "Edit areas"
                    </button>
                }
                    .into_any()
            }
        }}
        <p role="status" data-hook="areas-saved" hidden=move || !has_saved()>
            {move || has_saved().then_some("Saved.")}
        </p>
    }
}

#[component]
fn Controls(page: RwSignal<Page>, save: Callback<()>) -> impl IntoView {
    // What `of` the editor says; the default once it is closed.
    fn said<T: Default + PartialEq + Send + Sync + 'static>(
        page: RwSignal<Page>,
        of: impl Fn(&Editor) -> T + Send + Sync + 'static,
    ) -> Memo<T> {
        Memo::new(move |_| page.with(|page| page.editor().map(&of)).unwrap_or_default())
    }
    let place = said(page, Editor::place_text);
    let note = said(page, |editor| editor.note().to_owned());
    let has_failed = said(page, Editor::has_failed);
    let warning = said(page, Editor::warning);
    let is_dirty = said(page, Editor::is_dirty);
    let has_conflict = said(page, Editor::has_conflict);
    let can_go_on = said(page, Editor::can_go_on);
    let (can_edit, can_mark) = (said(page, Editor::can_edit), said(page, Editor::can_mark));
    let (can_undo, can_save) = (said(page, Editor::can_undo), said(page, Editor::can_save));
    let step = move |name: &'static str, sign: &'static str, by: [i32; 2]| {
        view! {
            <button
                class="mask-step"
                type="button"
                data-step=name
                aria-label=format!("Frame {name}")
                aria-disabled=move || flag(!can_edit.get())
                on:click=move |_| change(page, |editor| editor.step(by, false))
            >
                <span aria-hidden="true">{sign}</span>
            </button>
        }
    };
    let tools = TOOLS.map(|mark| {
        let Tool {
            name,
            label,
            meaning,
            ..
        } = tool(mark);
        view! {
            <li>
                <button
                    type="button"
                    data-tool=name
                    aria-describedby=format!("filter-tool-{name}")
                    aria-disabled=move || flag(!can_mark.get())
                    on:click=move |_| change(page, |editor| editor.mark(mark))
                >
                    {label}
                </button>
                <p class="filter-hint" id=format!("filter-tool-{name}")>
                    {meaning}
                </p>
            </li>
        }
    });
    let button =
        move |id: &'static str, text: &'static str, is_ready: Memo<bool>, run: fn(&mut Editor)| {
            view! {
                <button
                    id=id
                    type="button"
                    aria-disabled=move || flag(!is_ready.get())
                    on:click=move |_| keep_focus(|| change(page, run))
                >
                    {text}
                </button>
            }
        };
    view! {
        <div class="mask-editor" id=hooks::EDITOR>
            <div class="mask-steps" role="group" aria-label="Frame">
                {step("left", "\u{2190}", [-1, 0])}
                {step("up", "\u{2191}", [0, -1])}
                {step("down", "\u{2193}", [0, 1])}
                {step("right", "\u{2192}", [1, 0])}
                <button
                    type="button"
                    data-step="toggle"
                    aria-disabled=move || flag(!can_edit.get())
                    on:click=move |_| change(page, Editor::toggle)
                >
                    "Select or deselect"
                </button>
                <button
                    type="button"
                    data-step="none"
                    aria-disabled=move || flag(!can_edit.get())
                    on:click=move |_| change(page, Editor::clear_selection)
                >
                    "Select nothing"
                </button>
            </div>
            <p id=hooks::PLACE role="status">
                {move || place.get()}
            </p>
            <p class="filter-hint" id="filter-editor-help">
                "Select squares of the picture, then choose below what holds for them. With a mouse: click, or drag. With a finger: drag over them. A tap only moves the frame there; for a single square use the arrows above, then \"Select or deselect\". With a keyboard: the arrow keys on the picture, with Shift to select, and the space bar for one square."
            </p>
            <p class="filter-hint">
                "Everything here is about which events are shown. Recording goes on in any case. What you choose counts by day and at night."
            </p>
            <ul class="mask-tools" aria-label="What holds for the selected squares">
                {tools.into_iter().collect_view()}
            </ul>
            <p id=hooks::WARNING class="error" role="status" hidden=move || warning.get().is_none()>
                {move || warning.get()}
            </p>
            <p
                id=hooks::NOTE
                role="status"
                class:error=move || has_failed.get()
                data-dirty=move || flag(is_dirty.get())
                hidden=move || note.get().is_empty()
            >
                {move || note.get()}
            </p>
            {move || {
                has_conflict
                    .get()
                    .then(|| {
                        view! {
                            <div class="mask-choice" role="group" aria-label=move || {
                                if can_go_on.get() {
                                    "Changed somewhere else"
                                } else {
                                    "Another view of the camera"
                                }
                            }>
                                {button(
                                    hooks::NEWER,
                                    "Load the newer areas and lose my changes",
                                    has_conflict,
                                    Editor::load_newer,
                                )}
                                // Not for another view of the camera, for which they were not drawn.
                                {move || {
                                    can_go_on
                                        .get()
                                        .then(|| {
                                            button(
                                                hooks::GO_ON,
                                                "Go on with my changes on top of them",
                                                can_go_on,
                                                Editor::go_on,
                                            )
                                        })
                                }}
                            </div>
                        }
                    })
            }}
            <div class="mask-choice">
                {button(hooks::UNDO, "Undo", can_undo, Editor::undo)}
                <button
                    class="primary"
                    id=hooks::SAVE
                    type="button"
                    aria-describedby=hooks::WARNING
                    aria-disabled=move || flag(!can_save.get())
                    on:click=move |_| save.run(())
                >
                    "Save"
                </button>
                <button
                    id=hooks::CLOSE
                    type="button"
                    aria-disabled=move || flag(!can_edit.get())
                    on:click=move |_| keep_focus(|| page.update(Page::close_editor))
                >
                    {move || if is_dirty.get() { "Discard my changes" } else { "Close" }}
                </button>
            </div>
        </div>
    }
}

/// The question before changes are lost by leaving the page at the path `here`. `has_left` becomes whether the answer was to go.
pub(crate) fn leave(
    page: RwSignal<Page>,
    here: String,
    has_left: StoredValue<bool>,
) -> impl IntoView {
    view! { <Leave page here has_left /> }
}

#[component]
fn Leave(page: RwSignal<Page>, here: String, has_left: StoredValue<bool>) -> impl IntoView {
    let wish = StoredValue::new_local(None::<Wish>);
    let node = NodeRef::<html::Dialog>::new();
    // Nobody knows, so "lost" could be false.
    let is_open_end = move || {
        page.with(|page| {
            page.editor()
                .is_some_and(|e| e.is_saving() || e.is_unconfirmed())
        })
    };
    let guard = StoredValue::new_local(use_context::<Steps>().and_then(|steps| {
        let has_unsaved = move || page.try_with_untracked(Page::has_unsaved_areas) == Some(true);
        let ask = move |to| {
            // An earlier answer to go has led nowhere.
            let _ = has_left.try_set_value(false);
            let _ = wish.try_set_value(Some(to));
            if let Some(dialog) = node.try_get_untracked().flatten()
                && !dialog.open()
            {
                let _ = dialog.show_modal();
            }
        };
        LeaveGuard::new(steps, here, has_unsaved, ask)
    }));
    on_cleanup(move || {
        let _ = guard.try_update_value(|guard| *guard = None);
    });
    let close = move || {
        if let Some(dialog) = node.get_untracked() {
            dialog.close();
        }
    };
    let go = move |_: ev::MouseEvent| {
        close();
        has_left.set_value(true);
        // Taken out first: the page may be gone in the middle of it.
        let to = wish.try_update_value(Option::take).flatten();
        let run = guard.try_update_value(Option::take).flatten();
        if let (Some(to), Some(run)) = (to, run) {
            run.go(&to);
            let _ = guard.try_set_value(Some(run));
        }
    };
    view! {
        <dialog class="users-dialog" id=hooks::LEAVE aria-labelledby="filter-leave-title" node_ref=node>
            <h2 id="filter-leave-title">"Leave without saving?"</h2>
            <p>
                {move || {
                    if is_open_end() {
                        "It is not known yet whether your changes of the ignored areas are saved. If you leave now, this page cannot tell you."
                    } else {
                        "Your changes of the ignored areas are not saved. If you leave now, they are lost."
                    }
                }}
            </p>
            <p class="user-actions">
                // First, so it has the focus.
                <button id=hooks::STAY type="button" on:click=move |_| close()>
                    "Stay here"
                </button>
                <button id=hooks::GO class="danger" type="button" on:click=go>
                    "Leave without saving"
                </button>
            </p>
        </dialog>
    }
}
