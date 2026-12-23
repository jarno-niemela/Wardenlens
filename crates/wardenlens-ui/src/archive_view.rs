//! The Archive page (wasm only, task #310; ADR 0008 section 10, ADR 0010): a calendar, the timeline of one camera's local day
//! over both storage tiers with a badge on the archive's recordings, and an export of a range picked by dragging on the
//! timeline, saved as an MP4 through the clip route.
//!
//! Everything that is a decision lives in the pure [`crate::day`], [`crate::selection`], [`crate::archive`] and
//! [`crate::timeline`] modules and is tested natively; this file fetches and draws. The clip request, its retries, its size
//! bounds and the download are the full-screen view's (`recorded.rs`), not a second copy.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_location, use_navigate};
use web_sys::AbortController;

use crate::api::ops::LIST_CAMERAS;
use crate::api::types::{CameraDto, CameraList};
use crate::app::ArchiveMemory;
use crate::archive::{
    Listed, PageNotice, TICK_EVERY_HOURS, TierSpan, archive_data_ready, cut_after,
    export_file_name, hooks, listed_spans, may_touch_archive_in, notice_on_new_selection,
    page_notice, selection_text, tier_attribute, tier_badge, tier_spans,
};
use crate::archive_open::{
    Gesture, Press, Return, arrival_day, camera_at, camera_not_found, gesture, play_label,
    play_time,
};
use crate::day::{
    CivilDate, WEEKDAY_NAMES, day_bounds, day_label, day_offset_label, hour_ticks, local_clock,
    local_date, month_cells, month_label, offset_label, shift_month,
};
use crate::recorded::{ClipSource, ClipUse, DownloadSlot, fetch_clip, fetch_listing, whole_width};
use crate::routes::{archive_path, playback_path};
use crate::selection::{Bounds, Picked, Selection};
use crate::session::{SessionState, authed_client};
use crate::tiles::{Load, dedupe_by_id, flag};
use crate::timeline::{
    Axis, DRAW_WIDTH, MAX_WALL_MS, MIN_SPAN_UNITS, MIN_WALL_MS, Notice, clock_text,
};
use crate::web::{after_frames, now_ms, scroll_to_y, scroll_y, zone_offset_ms};

/// The Archive page's part of the readiness signal (`crate::ready`): the shell provides it and the page says whether its
/// first data load has rendered (the camera list answered and, when there is a camera, its first day read).
#[derive(Clone, Copy)]
pub(crate) struct ArchiveReady(pub(crate) RwSignal<bool>);

/// The pointer's press on the timeline, until it is released.
#[derive(Clone)]
struct Pressed {
    press: Press,
    /// The time under the pointer when it went down.
    ms: i64,
    /// `PointerEvent.pointerType`.
    pointer: String,
}

/// The height of the timeline's drawing, in the units of [`DRAW_WIDTH`].
const DRAW_HEIGHT: u32 = 24;
/// The width of the cursor's mark, in drawing units.
const CURSOR_UNITS: u32 = 3;
/// The narrowest the picked range is drawn, in drawing units.
const MIN_PICK_UNITS: u32 = 2;

/// The date of the browser's local clock at `ms`.
fn local_day_of(ms: i64) -> Option<CivilDate> {
    local_date(&zone_offset_ms, ms)
}

/// The Archive page, for the router.
pub(crate) fn archive_page(session: RwSignal<SessionState>) -> impl IntoView {
    view! { <ArchivePage session /> }
}

/// What the day's listing request writes. All signals, so the struct is `Copy`.
#[derive(Clone, Copy)]
struct Feed {
    load: RwSignal<Load>,
    segments: RwSignal<Vec<Listed>>,
    partial: RwSignal<bool>,
    /// The page's clock: the selection may not reach past it. Set when a listing is read and again when a selection starts or
    /// the timeline gets focus, so a page left open does not hold an old time.
    now: RwSignal<i64>,
    /// The number of the newest request; an answer to an older one is dropped.
    seq: RwSignal<u32>,
    session: RwSignal<SessionState>,
}

/// Reads the recordings of `camera` in `from..to` and replaces the timeline's content with them. Every reactive access after
/// the `.await` is a `try_*` form (the view may be gone by then; `tests/source_scan.rs`).
fn reload(feed: Feed, camera: &str, from: i64, to: i64) {
    let Some(id) = feed.seq.try_update_untracked(|n| {
        *n = n.wrapping_add(1);
        *n
    }) else {
        return;
    };
    feed.load.set(Load::Loading);
    let camera = camera.to_owned();
    spawn_local(async move {
        let result = fetch_listing(feed.session, &camera, from, to).await;
        if feed.seq.try_get_untracked() != Some(id) {
            return;
        }
        if let Ok((list, cut)) = result {
            let _ = feed.now.try_set(now_ms());
            let _ = feed.segments.try_set(list);
            let _ = feed.partial.try_set(cut);
            let _ = feed.load.try_set(Load::Ready);
        } else {
            // A `401` already ended the session (`authed_client`).
            let _ = feed.segments.try_set(Vec::new());
            let _ = feed.partial.try_set(false);
            let _ = feed.load.try_set(Load::Failed);
        }
    });
}

/// Reads the camera list once. A `401` ends the session.
fn load_cameras(
    session: RwSignal<SessionState>,
    cameras: RwSignal<Vec<CameraDto>>,
    load: RwSignal<Load>,
) {
    spawn_local(async move {
        let result = authed_client(session)
            .get::<CameraList>(&LIST_CAMERAS, &[], &[])
            .await;
        match result {
            Ok(list) => {
                let _ = cameras.try_set(dedupe_by_id(list.cameras));
                let _ = load.try_set(Load::Ready);
            }
            Err(_) => {
                // A `401` already ended the session (`authed_client`).
                let _ = load.try_set(Load::Failed);
            }
        }
    });
}

/// The state of an export that is under way or done.
#[derive(Clone, Copy)]
struct Export {
    notice: RwSignal<Notice>,
    busy: RwSignal<bool>,
    /// How many exports have been handed to the browser (`data-saved`: the browser tests wait on it).
    saved: RwSignal<u32>,
}

/// What an export holds on to between its request and the page's end.
struct ExportHold {
    abort: RefCell<Option<AbortController>>,
    slot: Rc<DownloadSlot>,
    /// `false` once the page is gone: the request ends itself.
    alive: Cell<bool>,
}

/// Asks the clip route for `picked` with `download=1` and hands the answer to the browser as a file.
fn export(
    hold: &Rc<ExportHold>,
    state: Export,
    session: RwSignal<SessionState>,
    camera: String,
    picked: Picked,
    touches: bool,
) {
    if state.busy.try_get_untracked() != Some(false) {
        return;
    }
    let _ = state.busy.try_set(true);
    let _ = state.notice.try_set(Notice::Loading);
    let hold = Rc::clone(hold);
    spawn_local(async move {
        let csrf = move || session.try_get_untracked().and_then(|s| s.csrf_token());
        let source = ClipSource {
            camera: &camera,
            csrf: &csrf,
            session,
        };
        let alive = || hold.alive.get();
        let how = ClipUse::Export {
            touches_archive: touches,
        };
        match fetch_clip(
            &source,
            &hold.abort,
            &alive,
            picked.from_ms,
            picked.to_ms,
            how,
        )
        .await
        {
            Err(Notice::None) => {
                let _ = state.notice.try_set(Notice::None);
            }
            Err(notice) => {
                let _ = state.notice.try_set(notice);
            }
            Ok((blob, _)) => {
                let name = export_file_name(&camera, picked.from_ms, picked.to_ms);
                let saved = name.is_some_and(|n| hold.slot.save(&blob, &n));
                if saved {
                    let _ = state.saved.try_update(|n| *n = n.saturating_add(1));
                    let _ = state.notice.try_set(Notice::None);
                } else {
                    let _ = state.notice.try_set(Notice::Failed);
                }
            }
        }
        let _ = state.busy.try_set(false);
    });
}

#[component]
fn ArchivePage(session: RwSignal<SessionState>) -> impl IntoView {
    // ---- what the page knows ----
    let cameras = RwSignal::new(Vec::<CameraDto>::new());
    let cameras_load = RwSignal::new(Load::Loading);
    let navigate = use_navigate();
    // The page follows its address (task #789). When the router moves on to another section, the shell drops this page before
    // its effects see the new address, so no other camera is asked for on the way out.
    let address = use_location().pathname;
    // Back from the player (task #761): the camera, the day and the scroll the page had when it opened it. Read once, and
    // dropped at any other address than the one it was left from.
    let memory = use_context::<ArchiveMemory>();
    let restored = memory
        .and_then(|m| m.0.try_update_untracked(Option::take))
        .flatten()
        .filter(|r| address.with_untracked(|a| *a == r.address));
    let remembered_scroll = restored.as_ref().map(|r| r.scroll_y);
    let today_now = || local_day_of(now_ms()).or_else(|| CivilDate::new(2026, 1, 1));
    let today = RwSignal::new(today_now());
    let first_day = arrival_day(restored.as_ref().map(|r| r.day), today.get_untracked());
    let day = RwSignal::new(first_day);
    let month = RwSignal::new(first_day.map_or((2026, 1), |d| (d.year(), d.month())));
    let feed = Feed {
        load: RwSignal::new(Load::Loading),
        segments: RwSignal::new(Vec::new()),
        partial: RwSignal::new(false),
        now: RwSignal::new(now_ms()),
        seq: RwSignal::new(0),
        session,
    };
    // A page left open goes stale: the time the selection may not pass and today are read again when a selection starts or the
    // timeline gets focus.
    let refresh_clock = move || {
        let now = now_ms();
        let _ = feed.now.try_set(now);
        // Only a change notifies: the calendar is rebuilt from `today`, and a key repeat must not rebuild it.
        let day_now = local_day_of(now).or_else(|| CivilDate::new(2026, 1, 1));
        if today.try_get_untracked().is_some_and(|d| d != day_now) {
            let _ = today.try_set(day_now);
        }
    };
    let selection = RwSignal::new(None::<Selection>);
    let dragging = RwSignal::new(false);
    let export_state = Export {
        notice: RwSignal::new(Notice::None),
        busy: RwSignal::new(false),
        saved: RwSignal::new(0),
    };
    let hold = StoredValue::new_local(Rc::new(ExportHold {
        abort: RefCell::new(None),
        slot: DownloadSlot::new(),
        alive: Cell::new(true),
    }));
    on_cleanup(move || {
        // The request in flight ends itself; the URL of a finished download is revoked with the slot.
        let _ = hold.try_with_value(|hold| {
            hold.alive.set(false);
            let controller = hold.abort.borrow_mut().take();
            if let Some(controller) = controller {
                controller.abort();
            }
            hold.slot.release();
        });
    });

    // ---- the day ----
    let day_range = Memo::new(move |_| day.get().and_then(|d| day_bounds(&zone_offset_ms, d)));
    // The offset of the shown day (both, when it has a change), not of today: a winter label on a summer day would be wrong.
    let zone_text = Memo::new(move |_| match day_range.get() {
        Some((from, to)) => day_offset_label(&zone_offset_ms, from, to),
        None => offset_label(zone_offset_ms(now_ms())),
    });
    let spans = Memo::new(move |_| feed.segments.with(|s| tier_spans(s)));
    let bounds = Memo::new(move |_| {
        day_range
            .get()
            .and_then(|(from, to)| Bounds::of_day(from, to, feed.now.get()))
    });
    let picked = Memo::new(move |_| {
        let b = bounds.get()?;
        selection.get()?.picked(&b)
    });

    load_cameras(session, cameras, cameras_load);
    // Derived, never set: the camera shown cannot disagree with the address.
    let camera = Memo::new(move |_| {
        let address = address.get();
        cameras.with(|c| {
            let ids: Vec<&str> = c.iter().map(|cam| cam.id.as_str()).collect();
            camera_at(&address, restored.as_ref(), &ids)
        })
    });
    let camera_name = Memo::new(move |_| {
        let id = camera.get();
        cameras
            .with(|c| {
                c.iter()
                    .find(|cam| Some(&cam.id) == id.as_ref())
                    .map(|cam| cam.display_name.clone())
            })
            .or(id)
            .unwrap_or_default()
    });
    let camera_notice = Memo::new(move |_| {
        let (address, shown) = (address.get(), camera_name.get());
        cameras.with(|c| {
            let ids: Vec<&str> = c.iter().map(|cam| cam.id.as_str()).collect();
            camera_not_found(&address, &ids, &shown)
        })
    });
    // Picking a camera replaces the address, which the page then follows. No history step: a menu driven with the arrow keys
    // changes at every key, and Back would have to undo each one. An id of the list is always a path segment (the server's ids
    // are a subset of them), so there is always an address.
    let pick = {
        let navigate = navigate.clone();
        move |id: String| {
            if let Some(path) = archive_path(&id) {
                navigate(
                    &path,
                    NavigateOptions {
                        replace: true,
                        scroll: false,
                        ..NavigateOptions::default()
                    },
                );
            }
        }
    };
    // A new camera or day: read its recordings and forget the selection and the last export's notice.
    Effect::new(move |_| {
        let (id, range) = (camera.get(), day_range.get());
        selection.set(None);
        export_state.notice.set(Notice::None);
        // The stretches of the camera and day that were shown are not this camera's or day's: none is drawn, linked or clickable
        // until the new listing arrives (a link or a click pairs the camera shown with the stretches shown).
        feed.segments.set(Vec::new());
        feed.partial.set(false);
        if let (Some(id), Some((from, to))) = (id, range) {
            reload(feed, &id, from, to);
        } else {
            feed.load.set(Load::Ready);
        }
    });
    if let Some(ArchiveReady(flag)) = use_context::<ArchiveReady>() {
        Effect::new(move |_| {
            flag.set(archive_data_ready(
                cameras_load.get(),
                cameras.with(|c| !c.is_empty()),
                feed.load.get(),
            ));
        });
        on_cleanup(move || {
            // The shell may be gone first.
            let _ = flag.try_set(false);
        });
    }
    // Back from the player, the page is scrolled to where it was once its first data has rendered (a page that is not yet as long
    // as it was could not be scrolled that far).
    if let Some(y) = remembered_scroll {
        let done = Rc::new(Cell::new(false));
        Effect::new(move |_| {
            let ready = archive_data_ready(
                cameras_load.get(),
                cameras.with(|c| !c.is_empty()),
                feed.load.get(),
            );
            if ready && !done.replace(true) {
                // The page may still grow a little after its data has rendered (the browser clamps a scroll to the page as it
                // was), so the scroll is set again a few frames later, unless the user has scrolled meanwhile.
                after_frames(2, move || {
                    scroll_to_y(y);
                    let first = scroll_y();
                    after_frames(8, move || {
                        if scroll_y() == first {
                            scroll_to_y(y);
                        }
                    });
                });
            }
        });
    }
    let notice = Memo::new(move |_| {
        page_notice(
            cameras_load.get(),
            cameras.with(|c| !c.is_empty()),
            day_range.with(Option::is_some),
            feed.load.get(),
            spans.with(Vec::len),
            feed.partial.get(),
        )
    });

    // ---- the timeline: pointer and keyboard ----
    let timeline_ref = NodeRef::<leptos::html::Div>::new();
    let svg_ref = NodeRef::<leptos::svg::Svg>::new();
    // Opens the full-screen recorded player at `path`, leaving what the page needs to come back to this camera and day.
    let open_player: StoredValue<Rc<dyn Fn(String)>, LocalStorage> = StoredValue::new_local({
        let navigate = navigate.clone();
        Rc::new(move |path: String| {
            if let (Some(memory), Some(id), Some(d)) =
                (memory, camera.get_untracked(), day.get_untracked())
            {
                let _ = memory.0.try_set(Some(Return {
                    address: address.get_untracked(),
                    camera: id,
                    day: d,
                    scroll_y: scroll_y(),
                    opened: path.clone(),
                }));
            }
            navigate(
                &path,
                NavigateOptions {
                    scroll: false,
                    ..NavigateOptions::default()
                },
            );
        })
    });
    let pressed = RwSignal::new(None::<Pressed>);
    let time_at = move |client_x: i32| -> Option<i64> {
        let (from, to) = day_range.get_untracked()?;
        let svg = svg_ref.get_untracked()?;
        let rect = svg.get_bounding_client_rect();
        let axis = whole_width(rect.width()).and_then(|w| Axis::new(from, to, w))?;
        Some(axis.px_to_ms(f64::from(client_x) - rect.left()))
    };
    // A new selection starts: the last export's notice is old news (one in flight keeps its own).
    let clear_export_notice = move || {
        let busy = export_state.busy.get_untracked();
        export_state
            .notice
            .update(|n| *n = notice_on_new_selection(*n, busy));
    };
    let on_down = move |ev: leptos::ev::PointerEvent| {
        // The primary button or a touch; not a right click.
        if ev.button() != 0 {
            return;
        }
        refresh_clock();
        let (Some(b), Some(ms)) = (bounds.get_untracked(), time_at(ev.client_x())) else {
            return;
        };
        if let Some(element) = timeline_ref.get_untracked() {
            // The drag goes on when the pointer leaves the element; a refusal only loses that.
            let _ = element.set_pointer_capture(ev.pointer_id());
            let _ = element.focus();
        }
        ev.prevent_default();
        clear_export_notice();
        pressed.set(Some(Pressed {
            press: Press::new(f64::from(ev.client_x()), f64::from(ev.client_y())),
            ms,
            pointer: ev.pointer_type(),
        }));
        selection.set(Some(Selection::press(&b, ms)));
        dragging.set(true);
    };
    let on_move = move |ev: leptos::ev::PointerEvent| {
        if !dragging.get_untracked() {
            return;
        }
        pressed.update(|p| {
            if let Some(p) = p {
                p.press = p.press.moved(
                    f64::from(ev.client_x()),
                    f64::from(ev.client_y()),
                    time_at(ev.client_x()).is_some(),
                );
            }
        });
        let (Some(b), Some(ms)) = (bounds.get_untracked(), time_at(ev.client_x())) else {
            return;
        };
        selection.update(|s| {
            if let Some(current) = s {
                *current = current.drag(&b, ms);
            }
        });
    };
    // The pointer went up or the browser took it away (`cancelled`). A click on a recorded stretch plays it; a drag selects (and
    // never plays); a cancelled gesture does neither (the decision is `archive_open::gesture`).
    let finish = {
        move |ev: &leptos::ev::PointerEvent, cancelled: bool| {
            if !dragging.get_untracked() {
                return;
            }
            dragging.set(false);
            let press = pressed.get_untracked();
            pressed.set(None);
            let Some(b) = bounds.get_untracked() else {
                return;
            };
            let outcome = press.as_ref().map_or(Gesture::Cancelled, |p| {
                gesture(
                    p.press.moved(
                        f64::from(ev.client_x()),
                        f64::from(ev.client_y()),
                        time_at(ev.client_x()).is_some(),
                    ),
                    &p.pointer,
                    cancelled,
                )
            });
            match outcome {
                Gesture::Drag => {
                    // The final position of the pointer counts, too.
                    let moved = time_at(ev.client_x());
                    selection.update(|s| {
                        if let Some(current) = s {
                            let at = moved.map_or(*current, |ms| current.drag(&b, ms));
                            *current = at.release(&b);
                        }
                    });
                }
                Gesture::Cancelled => selection.set(None),
                Gesture::Click => {
                    // A click selects nothing: the cursor stays where it was pressed.
                    let at = press.map(|p| p.ms);
                    selection.set(at.map(|ms| Selection::at(&b, ms)));
                    let target = at
                        .zip(day_range.get_untracked())
                        .and_then(|(ms, (from, to))| {
                            spans.with_untracked(|s| play_time(s, from, to, ms))
                        })
                        .zip(camera.get_untracked())
                        .and_then(|(ms, id)| playback_path(&id, ms));
                    if let Some(path) = target {
                        let open = open_player.get_value();
                        open(path);
                    }
                }
            }
        }
    };
    let on_up = move |ev: leptos::ev::PointerEvent| finish(&ev, false);
    let on_cancel = move |ev: leptos::ev::PointerEvent| finish(&ev, true);
    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        refresh_clock();
        let Some(b) = bounds.get_untracked() else {
            return;
        };
        let start_at = spans
            .with_untracked(|s| s.first().map(|t| t.span.start_ms))
            .unwrap_or_else(|| b.start_ms());
        let current = selection
            .get_untracked()
            .unwrap_or_else(|| Selection::at(&b, start_at));
        if let Some(next) = current.key(&b, &ev.key(), ev.shift_key()) {
            ev.prevent_default();
            clear_export_notice();
            selection.set(Some(next));
        }
    };

    // ---- the export ----
    let do_export = move |_| {
        let (Some(p), Some(id)) = (picked.get_untracked(), camera.get_untracked()) else {
            return;
        };
        // A listing that was cut short may hide archive segments past what it read.
        let partial = feed.partial.get_untracked();
        let cut = feed
            .segments
            .with_untracked(|segments| cut_after(segments, partial));
        let touches = spans.with_untracked(|s| may_touch_archive_in(s, cut, p.from_ms, p.to_ms));
        let _ = hold.try_with_value(|hold| export(hold, export_state, session, id, p, touches));
    };
    let clear = move |_| selection.set(None);

    // ---- the calendar ----
    let today_month = Memo::new(move |_| today.get().map_or((2026, 1), |d| (d.year(), d.month())));
    let previous_month = move |_| {
        let (y, m) = month.get_untracked();
        if let Some(next) = shift_month(y, m, -1) {
            month.set(next);
        }
    };
    let next_month = move |_| {
        let (y, m) = month.get_untracked();
        if let Some(next) = shift_month(y, m, 1).filter(|n| *n <= today_month.get_untracked()) {
            month.set(next);
        }
    };
    let at_last_month = Memo::new(move |_| month.get() >= today_month.get());
    let cells = Memo::new(move |_| {
        let (y, m) = month.get();
        month_cells(y, m).unwrap_or_default()
    });

    view! {
        <section
            class="archive"
            id=hooks::PAGE
            data-camera-id=move || camera.get()
            data-day=move || day.get().map(CivilDate::iso)
            data-zone=move || zone_text.get()
            data-day-start=move || day_range.get().map(|r| r.0)
            data-day-end=move || day_range.get().map(|r| r.1)
        >
            <h1>"Archive"</h1>
            <div class="archive-controls">
                <label for=hooks::CAMERA>"Camera"</label>
                <select
                    id=hooks::CAMERA
                    prop:value=move || camera.get().unwrap_or_default()
                    on:change=move |ev| pick(event_target_value(&ev))
                >
                    <For
                        each=move || cameras.get()
                        key=|c| (c.id.clone(), c.display_name.clone())
                        children=move |c| {
                            let id = c.id.clone();
                            view! {
                                <option value=c.id.clone() selected=move || camera.get() == Some(id.clone())>
                                    {c.display_name.clone()}
                                </option>
                            }
                        }
                    />
                </select>
                <span class="archive-zone">{move || format!("Times in {}", zone_text.get())}</span>
            </div>
            <p
                class="archive-notice"
                id=hooks::CAMERA_NOTICE
                role="status"
                hidden=move || camera_notice.with(Option::is_none)
            >
                {move || camera_notice.get()}
            </p>
            <div class="archive-body">
                <div class="archive-calendar" id=hooks::CALENDAR data-month=move || {
                    let (y, m) = month.get();
                    format!("{y:04}-{m:02}")
                }>
                    <div class="archive-month-bar">
                        <button
                            type="button"
                            id=hooks::PREVIOUS_MONTH
                            aria-label="Previous month"
                            disabled=move || {
                                let (y, m) = month.get();
                                shift_month(y, m, -1).is_none()
                            }
                            on:click=previous_month
                        >
                            "\u{2039}"
                        </button>
                        <span class="archive-month" aria-live="polite">
                            {move || {
                                let (y, m) = month.get();
                                month_label(y, m)
                            }}
                        </span>
                        <button
                            type="button"
                            id=hooks::NEXT_MONTH
                            aria-label="Next month"
                            disabled=move || at_last_month.get()
                            on:click=next_month
                        >
                            "\u{203A}"
                        </button>
                    </div>
                    <div class="archive-grid">
                        {WEEKDAY_NAMES
                            .into_iter()
                            .map(|name| view! { <span class="archive-weekday">{name}</span> })
                            .collect_view()}
                        {move || {
                            cells
                                .get()
                                .into_iter()
                                .map(|cell| match cell {
                                    None => view! { <span class="archive-blank"></span> }.into_any(),
                                    Some(date) => {
                                        let now_day = today.get();
                                        let usable = date <= now_day.unwrap_or(date)
                                            && day_bounds(&zone_offset_ms, date).is_some();
                                        view! {
                                            <button
                                                type="button"
                                                class=hooks::DAY_CLASS
                                                data-date=date.iso()
                                                aria-label=day_label(date)
                                                aria-pressed=move || flag(day.get() == Some(date))
                                                aria-current=if now_day == Some(date) { Some("date") } else { None }
                                                disabled=!usable
                                                on:click=move |_| day.set(Some(date))
                                            >
                                                {date.day()}
                                            </button>
                                        }
                                            .into_any()
                                    }
                                })
                                .collect_view()
                        }}
                    </div>
                </div>
                <div class="archive-day-panel">
                    <h2 id="archive-day-label">
                        {move || day.get().map_or_default(day_label)}
                    </h2>
                    <p
                        class="archive-notice"
                        id=hooks::NOTICE
                        role="status"
                        data-notice=move || notice.get().attribute()
                        hidden=move || notice.get() == PageNotice::None
                    >
                        {move || notice.get().text()}
                    </p>
                    <div
                        class="timeline archive-timeline"
                        id=hooks::TIMELINE
                        node_ref=timeline_ref
                        role="slider"
                        tabindex="0"
                        aria-label="Recordings of the day. Drag, or hold Shift and press the arrow keys, to select a range."
                        aria-valuemin=move || day_range.get().map(|r| r.0)
                        aria-valuemax=move || day_range.get().map(|r| r.1)
                        aria-valuenow=move || selection.get().map(|s| s.head())
                        aria-valuetext=move || {
                            picked
                                .get()
                                .and_then(|p| selection_text(&zone_offset_ms, &p))
                                .unwrap_or_else(|| "Nothing selected".to_owned())
                        }
                        data-recordings=move || match feed.load.get() {
                            Load::Loading => "loading",
                            Load::Ready => "ready",
                            Load::Failed => "failed",
                        }
                        data-spans=move || spans.with(Vec::len)
                        data-window-start=move || day_range.get().map(|r| r.0)
                        data-window-end=move || day_range.get().map(|r| r.1)
                        data-selection-from=move || picked.get().map(|p| p.from_ms)
                        data-selection-to=move || picked.get().map(|p| p.to_ms)
                        data-selection-capped=move || flag(picked.get().is_some_and(|p| p.capped))
                        on:focus=move |_| refresh_clock()
                        on:pointerdown=on_down
                        on:pointermove=on_move
                        on:pointerup=on_up
                        on:pointercancel=on_cancel
                        on:keydown=on_key
                    >
                        <svg
                            node_ref=svg_ref
                            class="timeline-svg"
                            viewBox=format!("0 0 {DRAW_WIDTH} {DRAW_HEIGHT}")
                            preserveAspectRatio="none"
                            aria-hidden="true"
                        >
                            {move || {
                                let (from, to) = day_range.get()?;
                                let axis = Axis::new(from, to, DRAW_WIDTH)?;
                                Some(
                                    hour_ticks(&zone_offset_ms, from, to, TICK_EVERY_HOURS)
                                        .into_iter()
                                        .map(|(ms, _)| {
                                            let x = axis.whole_px(ms).to_string();
                                            view! {
                                                <line
                                                    class="timeline-tick"
                                                    x1=x.clone()
                                                    x2=x
                                                    y1="0"
                                                    y2=DRAW_HEIGHT.to_string()
                                                ></line>
                                            }
                                        })
                                        .collect_view(),
                                )
                            }}
                            <For
                                each=move || {
                                    let window = day_range.get();
                                    spans
                                        .get()
                                        .into_iter()
                                        .filter_map(|t| window.map(|w| (t, w)))
                                        .collect::<Vec<_>>()
                                }
                                key=|(t, w)| (t.span.start_ms, t.span.end_ms, tier_attribute(t.tier), w.0, w.1)
                                children=move |(t, (from, to))| {
                                    let (x, width) = Axis::new(from, to, DRAW_WIDTH)
                                        .map_or((0, 0), |a| {
                                            a.span_rect(t.span.start_ms, t.span.end_ms, MIN_SPAN_UNITS)
                                        });
                                    view! {
                                        <rect
                                            class=format!("timeline-span timeline-span-{}", tier_attribute(t.tier))
                                            data-tier=tier_attribute(t.tier)
                                            x=x.to_string()
                                            y="0"
                                            width=width.to_string()
                                            height=DRAW_HEIGHT.to_string()
                                        ></rect>
                                    }
                                }
                            />
                            {move || {
                                let (from, to) = day_range.get()?;
                                let axis = Axis::new(from, to, DRAW_WIDTH)?;
                                let p = picked.get()?;
                                let (x, width) = axis.span_rect(p.from_ms, p.to_ms, MIN_PICK_UNITS);
                                Some(
                                    view! {
                                        <rect
                                            class="timeline-selection"
                                            x=x.to_string()
                                            y="0"
                                            width=width.to_string()
                                            height=DRAW_HEIGHT.to_string()
                                        ></rect>
                                    },
                                )
                            }}
                            {move || {
                                let (from, to) = day_range.get()?;
                                let axis = Axis::new(from, to, DRAW_WIDTH)?;
                                let head = selection.get()?.head();
                                let x = axis.mark_x(head, CURSOR_UNITS);
                                Some(
                                    view! {
                                        <rect
                                            class="timeline-cursor"
                                            x=x.to_string()
                                            y="0"
                                            width=CURSOR_UNITS.to_string()
                                            height=DRAW_HEIGHT.to_string()
                                        ></rect>
                                    },
                                )
                            }}
                        </svg>
                    </div>
                    <div class="timeline-labels" aria-hidden="true">
                        {move || {
                            let (from, to) = day_range.get()?;
                            let mid = from.saturating_add(to.saturating_sub(from).div_euclid(2));
                            Some(
                                [from, mid, to]
                                    .map(|ms| {
                                        // The end of the day is the instant after its last second: label it by the one before.
                                        let shown = if ms == to { ms.saturating_sub(1) } else { ms };
                                        let text = if ms == to {
                                            "24:00".to_owned()
                                        } else {
                                            local_clock(&zone_offset_ms, shown)
                                                .map_or_default(|t| t.chars().take(5).collect::<String>())
                                        };
                                        view! { <span>{text}</span> }
                                    })
                                    .into_iter()
                                    .collect_view(),
                            )
                        }}
                    </div>
                    <p class="archive-selection" id=hooks::SELECTION aria-live="polite">
                        {move || {
                            picked
                                .get()
                                .and_then(|p| selection_text(&zone_offset_ms, &p))
                                .map_or_else(
                                    || "Drag on the timeline to select a range to export.".to_owned(),
                                    |text| format!("Selected {text}"),
                                )
                        }}
                    </p>
                    <p class="archive-capped" hidden=move || !picked.get().is_some_and(|p| p.capped)>
                        {format!(
                            "A range is at most {} long; the selection was held at that.",
                            crate::archive::duration_text(crate::selection::MAX_RANGE_MS)
                        )}
                    </p>
                    <div class="archive-actions">
                        <button
                            type="button"
                            id=hooks::EXPORT
                            disabled=move || picked.get().is_none() || export_state.busy.get()
                            on:click=do_export
                        >
                            "Export MP4"
                        </button>
                        <button
                            type="button"
                            id=hooks::CLEAR
                            disabled=move || selection.get().is_none()
                            on:click=clear
                        >
                            "Clear"
                        </button>
                    </div>
                    <p
                        class="archive-export-notice"
                        id=hooks::EXPORT_NOTICE
                        role="status"
                        data-export-state=move || export_state.notice.get().attribute()
                        data-saved=move || export_state.saved.get()
                        hidden=move || export_state.notice.get() == Notice::None
                    >
                        {move || export_state.notice.get().text()}
                    </p>
                    <ul class="archive-spans" id=hooks::SPANS aria-label="Recorded stretches of the day">
                        {move || {
                            let all = spans.get();
                            let (shown, more) = listed_spans(all.len());
                            let id = camera.get();
                            let name = camera_name.get();
                            let mut items = all
                                .into_iter()
                                .take(shown)
                                .map(|t| span_item(t, id.as_deref(), &name, &open_player.get_value()))
                                .collect::<Vec<_>>();
                            if more > 0 {
                                items
                                    .push(
                                        view! { <li class="archive-more">{format!("and {more} more")}</li> }
                                            .into_any(),
                                    );
                            }
                            items
                        }}
                    </ul>
                </div>
            </div>
        </section>
    }
}

/// One line of the list of recorded stretches: a link that plays the stretch from its start in the full-screen player (a
/// focusable `<a>` with the camera and the local start in its name; Enter follows it), the local times and, for the archive,
/// the badge.
fn span_item(
    t: TierSpan,
    camera: Option<&str>,
    camera_name: &str,
    open_player: &Rc<dyn Fn(String)>,
) -> AnyView {
    let clock = |ms: i64| {
        local_clock(&zone_offset_ms, ms)
            .or_else(|| clock_text(ms.clamp(MIN_WALL_MS, MAX_WALL_MS.saturating_sub(1))))
            .unwrap_or_default()
    };
    let text = format!("{} to {}", clock(t.span.start_ms), clock(t.span.end_ms));
    let badge = tier_badge(t.tier).map(|label| {
        view! {
            <span class=hooks::BADGE_CLASS data-tier=tier_attribute(t.tier)>
                {label}
            </span>
        }
    });
    let href = camera.and_then(|id| playback_path(id, t.span.start_ms));
    let label = play_label(camera_name, &clock(t.span.start_ms));
    let link = href.map(|href| {
        let (target, open_player) = (href.clone(), Rc::clone(open_player));
        let on_click = move |ev: leptos::ev::MouseEvent| {
            // A modified click or another button is the browser's own (a new tab).
            if ev.default_prevented()
                || ev.button() != 0
                || ev.ctrl_key()
                || ev.meta_key()
                || ev.shift_key()
                || ev.alt_key()
            {
                return;
            }
            ev.prevent_default();
            open_player(target.clone());
        };
        view! {
            <a class=hooks::PLAY_CLASS href=href aria-label=label on:click=on_click>
                {text.clone()}
            </a>
        }
    });
    view! {
        <li data-tier=tier_attribute(t.tier) data-start=t.span.start_ms data-end=t.span.end_ms>
            {match link {
                Some(link) => link.into_any(),
                None => view! { <span class="archive-span-time">{text}</span> }.into_any(),
            }}
            {badge}
        </li>
    }
    .into_any()
}
